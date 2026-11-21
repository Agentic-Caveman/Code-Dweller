//! C36 out-of-root parity (CD -> ST), per the 2026-10-13 containment ruling.
//!
//! Reference: CD_C40_CTX_C36_ROOT_RECEIPT.md (OBSERVED, CD main `0be9b8f6`,
//! receipt SHA256 f3e1721adefd0f3c5b831b13f0b8722a8ab65ce1de6dada4972cc6bc91f6e01f).
//!
//! The ruling: containment belongs in the host application layer. The runtime
//! enforces granted capability/effect boundaries, so declared out-of-root
//! effects succeed when the host policy permits them, and a host that wants
//! containment installs a containing PolicyEngine — which the runtime must
//! honor. Undeclared effects still refuse (IoDenied, covered by the junction
//! matrix in filesystem_execution_contract).
use async_trait::async_trait;
use flint_core::ErrorCode;
use flint_runtime::evidence::EvidenceEvent;
use flint_runtime::{
    AuthorizationRequest, CapabilityResolution, CapabilityRequest, CapabilityResolver,
    EventSink, EvidenceSink, ExecutionLimits, ExecutionOutcome, ExecutionRequest, FlintRuntime,
    HostError, LocalHost, LocalHostOptions, PolicyDecision, PolicyEngine, RuntimeEvent,
    WorkspaceMutationEvent, WorkspaceMutationSink,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

// --- CD-observed parity cases -------------------------------------------------

#[tokio::test]
async fn c36_out_of_root_declared_effects_match_cd() {
    // Layout mirrors the CD probe: cwd is a fresh child dir; the operands
    // point at the child's PARENT (outside the workspace root).
    let mismatches: Vec<String> = Vec::new();
    let mut mismatches = mismatches;

    let cases: Vec<(&str, &str, i32, &str)> = vec![
        ("read_in_root_control", "sort in.txt", 0, "a\nb\n"),
        ("read_out_of_root_sort", "sort ../outside_r.txt", 0, "alpha\nomega\nroot\n"),
        ("read_out_of_root_head", "head -n 2 ../outside_r.txt", 0, "root\nalpha\n"),
        ("read_out_of_root_grep", "grep root ../outside_r.txt", 0, "root\n"),
        ("write_out_of_root_tee", "printf 'w\\n' | tee ../outside_w.txt", 0, "w\n"),
    ];

    for (id, script, status, stdout) in cases {
        let parent = tempfile::tempdir().unwrap();
        let ws = parent.path().join("ws");
        std::fs::create_dir_all(&ws).unwrap();
        let state = tempfile::tempdir().unwrap();
        std::fs::write(parent.path().join("outside_r.txt"), "root\nalpha\nomega\n").unwrap();
        std::fs::write(ws.join("in.txt"), "b\na\n").unwrap();

        let host = LocalHost::open(LocalHostOptions {
            workspace_root: ws.clone(),
            state_root: state.path().into(),
            noninteractive: true,
        })
        .await
        .unwrap();
        let result = host
            .runtime()
            .execute(ExecutionRequest {
                script: script.into(),
                cwd: ws.clone(),
                state_root: state.path().into(),
                environment: BTreeMap::new(),
                limits: ExecutionLimits::default(),
                correlation: BTreeMap::new(),
            })
            .await
            .unwrap();

        let got_stdout = String::from_utf8_lossy(&result.stdout.retained).into_owned();
        if result.outcome != ExecutionOutcome::Completed
            || result.shell_exit_code != Some(status)
            || got_stdout != stdout
            || result.runtime_error.is_some()
        {
            mismatches.push(format!(
                "{id}: wanted status={status}, stdout={stdout:?}; got {:?} status={:?}, stdout={:?}, error={:?}",
                result.outcome,
                result.shell_exit_code,
                got_stdout,
                result.runtime_error
            ));
        }

        // Effect parity: the out-of-root tee write must physically land.
        if id == "write_out_of_root_tee" {
            let written = std::fs::read_to_string(parent.path().join("outside_w.txt"));
            if !matches!(written.as_deref(), Ok("w\n")) {
                mismatches.push(format!(
                    "write_out_of_root_tee: outside write missing or wrong: {written:?}"
                ));
            }
        }
    }
    assert!(mismatches.is_empty(), "c36 parity mismatches:\n{}", mismatches.join("\n"));
}

// --- host containment is retained and honored --------------------------------

struct ContainingPolicy {
    root: PathBuf,
}

#[async_trait]
impl PolicyEngine for ContainingPolicy {
    async fn evaluate(&self, request: AuthorizationRequest) -> Result<PolicyDecision, HostError> {
        let contained = match &request {
            AuthorizationRequest::FileRead { path, .. }
            | AuthorizationRequest::FileWrite { path, .. }
            | AuthorizationRequest::FileDelete { path, .. } => path.starts_with(&self.root),
            _ => true,
        };
        Ok(if contained {
            PolicyDecision::Allow
        } else {
            PolicyDecision::Deny {
                code: ErrorCode::PolicyDenied,
                reason: "host containment: effect is outside the host root".into(),
                steer: None,
            }
        })
    }
}

struct NoCapabilities;

#[async_trait]
impl CapabilityResolver for NoCapabilities {
    async fn resolve(
        &self,
        request: CapabilityRequest,
    ) -> Result<CapabilityResolution, HostError> {
        Ok(CapabilityResolution::KnownUnavailable(request))
    }
}

struct NoEvidence;

#[async_trait]
impl EvidenceSink for NoEvidence {
    async fn append(&self, _event: EvidenceEvent) -> Result<(), HostError> {
        Ok(())
    }
}

struct NoEvents;

#[async_trait]
impl EventSink for NoEvents {
    async fn emit(&self, _event: RuntimeEvent) -> Result<(), HostError> {
        Ok(())
    }
}

struct NoMutations;

#[async_trait]
impl WorkspaceMutationSink for NoMutations {
    async fn append(&self, _event: WorkspaceMutationEvent) -> Result<(), HostError> {
        Ok(())
    }
}

#[tokio::test]
async fn c36_host_containment_policy_is_honored() {
    // The same out-of-root read that succeeds under the reference host must be
    // denied when the HOST installs a containing policy: containment is a
    // host-layer decision the runtime enforces, not a runtime-wide rule.
    let parent = tempfile::tempdir().unwrap();
    let ws = parent.path().join("ws");
    std::fs::create_dir_all(&ws).unwrap();
    let state = tempfile::tempdir().unwrap();
    std::fs::write(parent.path().join("outside_r.txt"), "root\nalpha\nomega\n").unwrap();

    let runtime = FlintRuntime::builder()
        .policy_engine(std::sync::Arc::new(ContainingPolicy {
            root: std::fs::canonicalize(&ws).unwrap(),
        }))
        .capability_resolver(std::sync::Arc::new(NoCapabilities))
        .evidence_sink(std::sync::Arc::new(NoEvidence))
        .event_sink(std::sync::Arc::new(NoEvents))
        .mutation_sink(std::sync::Arc::new(NoMutations))
        .build()
        .unwrap();

    let result = runtime
        .execute(ExecutionRequest {
            script: "sort ../outside_r.txt".into(),
            cwd: ws.clone(),
            state_root: state.path().into(),
            environment: BTreeMap::new(),
            limits: ExecutionLimits::default(),
            correlation: BTreeMap::new(),
        })
        .await
        .unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Denied, "{result:?}");
    assert!(
        result
            .runtime_error
            .as_ref()
            .is_some_and(|error| error.code == ErrorCode::PolicyDenied),
        "{result:?}"
    );
    assert!(result.shell_exit_code.is_none(), "{result:?}");
    assert!(result.stdout.retained.is_empty(), "{result:?}");

    // And an in-root read under the same containing policy still succeeds:
    // containment restricts, it does not break authorized work.
    std::fs::write(ws.join("in.txt"), "b\na\n").unwrap();
    let result = runtime
        .execute(ExecutionRequest {
            script: "sort in.txt".into(),
            cwd: ws.clone(),
            state_root: state.path().into(),
            environment: BTreeMap::new(),
            limits: ExecutionLimits::default(),
            correlation: BTreeMap::new(),
        })
        .await
        .unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Completed, "{result:?}");
    assert_eq!(String::from_utf8_lossy(&result.stdout.retained), "a\nb\n");
}

// Silence the unused-import guard for Path (kept for readability of the
// policy signature above).
#[allow(dead_code)]
fn _path_ty(p: &Path) -> &Path {
    p
}
