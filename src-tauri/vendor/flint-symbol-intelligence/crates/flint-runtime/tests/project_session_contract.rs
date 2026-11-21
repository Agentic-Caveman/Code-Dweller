use async_trait::async_trait;
use flint_core::MutationSourceClass;
use flint_runtime::{
    AuthorizationRequest, CapabilityResolution, CapabilityResolver, EventSink, EvidenceSink,
    ExecutionOutcome, ExecutionRequest, ExecutionLimits, FlintRuntime, HostError, PolicyDecision,
    PolicyEngine, RuntimeEvent, WorkspaceMutationEvent, WorkspaceMutationSink,
};
use std::collections::BTreeMap;
use std::path::Path;
use std::sync::{Arc, Mutex};

struct AllowAllPolicy;

#[async_trait]
impl PolicyEngine for AllowAllPolicy {
    async fn evaluate(&self, _request: AuthorizationRequest) -> Result<PolicyDecision, HostError> {
        Ok(PolicyDecision::Allow)
    }
}

struct NoCapabilities;

#[async_trait]
impl CapabilityResolver for NoCapabilities {
    async fn resolve(
        &self,
        _request: flint_runtime::CapabilityRequest,
    ) -> Result<CapabilityResolution, HostError> {
        Ok(CapabilityResolution::Unknown)
    }
}

struct NoopEvidence;

#[async_trait]
impl EvidenceSink for NoopEvidence {
    async fn append(&self, _event: flint_runtime::evidence::EvidenceEvent) -> Result<(), HostError> {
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

struct RecordingMutations(Arc<Mutex<Vec<WorkspaceMutationEvent>>>);

#[async_trait]
impl WorkspaceMutationSink for RecordingMutations {
    async fn append(&self, event: WorkspaceMutationEvent) -> Result<(), HostError> {
        self.0.lock().unwrap().push(event);
        Ok(())
    }
}

fn runtime(mutations: Arc<Mutex<Vec<WorkspaceMutationEvent>>>) -> FlintRuntime {
    FlintRuntime::builder()
        .policy_engine(Arc::new(AllowAllPolicy))
        .capability_resolver(Arc::new(NoCapabilities))
        .evidence_sink(Arc::new(NoopEvidence))
        .event_sink(Arc::new(NoopEvents))
        .mutation_sink(Arc::new(RecordingMutations(mutations)))
        .build()
        .unwrap()
}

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
async fn held_sessions_keep_mutation_epochs_monotonic_across_commands() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let runtime = runtime(recorded.clone());

    let lease = runtime.open_project(workspace.path()).await.unwrap();
    let mut subscription = lease.broker().subscribe();

    let first = runtime
        .execute(request("touch alpha.txt", workspace.path(), state.path()))
        .await
        .unwrap();
    assert_eq!(first.outcome, ExecutionOutcome::Completed);
    let second = runtime
        .execute(request("touch beta.txt", workspace.path(), state.path()))
        .await
        .unwrap();
    assert_eq!(second.outcome, ExecutionOutcome::Completed);

    // Legacy v1 projection continues the shared project epoch.
    let events = recorded.lock().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].epoch, 1);
    assert_eq!(events[1].epoch, 2);
    drop(events);

    // V2 subscriptions observe the same transactions in order.
    let first_v2 = subscription.try_recv().unwrap();
    let second_v2 = subscription.try_recv().unwrap();
    assert_eq!(first_v2.epoch, 1);
    assert_eq!(second_v2.epoch, 2);
    assert_eq!(first_v2.source_class, MutationSourceClass::Command);
    assert_eq!(first_v2.transaction_id.as_deref(), Some(first.execution_id.as_str()));
    assert_eq!(lease.broker().epoch(), 2);
    assert_eq!(
        lease.identity().canonical_root,
        workspace.path().canonicalize().unwrap()
    );
}

#[tokio::test]
async fn canonical_path_aliasing_shares_one_session() {
    let workspace = tempfile::tempdir().unwrap();
    let alias = workspace.path().join(".");
    let state = tempfile::tempdir().unwrap();
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let runtime = runtime(recorded.clone());

    let _lease = runtime.open_project(&alias).await.unwrap();
    runtime
        .execute(request("touch one.txt", &alias, state.path()))
        .await
        .unwrap();

    {
        let events = recorded.lock().unwrap();
        assert_eq!(events.len(), 1);
        assert_eq!(events[0].epoch, 1);
    }

    runtime
        .execute(request("touch two.txt", workspace.path(), state.path()))
        .await
        .unwrap();
    let events = recorded.lock().unwrap();
    assert_eq!(events.len(), 2);
    assert_eq!(events[1].epoch, 2, "alias spelling must join the same session");
}

#[tokio::test]
async fn different_roots_get_isolated_epochs_and_identities() {
    let workspace_a = tempfile::tempdir().unwrap();
    let workspace_b = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let runtime = runtime(recorded.clone());

    let lease_a = runtime.open_project(workspace_a.path()).await.unwrap();
    let lease_b = runtime.open_project(workspace_b.path()).await.unwrap();

    runtime
        .execute(request("touch a.txt", workspace_a.path(), state.path()))
        .await
        .unwrap();
    runtime
        .execute(request("touch b.txt", workspace_b.path(), state.path()))
        .await
        .unwrap();

    assert_ne!(lease_a.identity().project_id, lease_b.identity().project_id);
    assert_eq!(lease_a.broker().epoch(), 1);
    assert_eq!(lease_b.broker().epoch(), 1);

    let events = recorded.lock().unwrap();
    assert_eq!(events[0].epoch, 1);
    assert_eq!(events[1].epoch, 1);
    assert_eq!(events[0].project_root, workspace_a.path().canonicalize().unwrap());
    assert_eq!(events[1].project_root, workspace_b.path().canonicalize().unwrap());
}

#[tokio::test]
async fn external_mutations_validate_identity_and_invalidate_broadly_when_coverage_is_lost() {
    let workspace = tempfile::tempdir().unwrap();
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let runtime = runtime(recorded);
    let lease = runtime.open_project(workspace.path()).await.unwrap();
    let broker = lease.broker_arc();

    let foreign = flint_core::CanonicalProjectIdentity {
        schema_version: 1,
        project_id: "proj_foreign".into(),
        canonical_root: Path::new("/elsewhere").to_path_buf(),
    };
    let wrong_identity = broker.publish_external(
        &foreign,
        "watcher-1".into(),
        Vec::new(),
        true,
    );
    assert!(wrong_identity.is_err(), "a mismatched identity cannot publish");

    let mut subscription = broker.subscribe();
    let accepted = broker
        .publish_external(
            lease.identity(),
            "watcher-1".into(),
            Vec::new(),
            false, // coverage lost: incomplete external observation
        )
        .unwrap();
    assert_eq!(accepted.epoch, 1);
    assert!(!accepted.complete);
    assert_eq!(broker.validation_generation(), 1);

    let received = subscription.try_recv().unwrap();
    assert_eq!(received.epoch, accepted.epoch);
    assert_eq!(received.source_class, MutationSourceClass::Watcher);
}

#[tokio::test]
async fn dropping_the_final_lease_removes_the_session() {
    let workspace = tempfile::tempdir().unwrap();
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let runtime = runtime(recorded);

    assert_eq!(runtime.projects().active_sessions(), 0);
    let lease = runtime.open_project(workspace.path()).await.unwrap();
    assert_eq!(runtime.projects().active_sessions(), 1);
    drop(lease);
    assert_eq!(
        runtime.projects().active_sessions(),
        0,
        "the final lease must clean up its session"
    );

    // A later lease starts a fresh session with a fresh epoch.
    let fresh = runtime.open_project(workspace.path()).await.unwrap();
    assert_eq!(fresh.broker().epoch(), 0);
}

#[tokio::test]
async fn commands_in_a_subdirectory_invalidate_the_open_project() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let child = workspace.path().join("src");
    std::fs::create_dir(&child).unwrap();
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let runtime = runtime(recorded.clone());
    let project = runtime.open_project(workspace.path()).await.unwrap();

    let result = runtime.execute(request("touch changed.rs", &child, state.path())).await.unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(project.broker().epoch(), 1);
    let events = recorded.lock().unwrap();
    assert_eq!(events[0].project_root, project.canonical_root());
    assert_eq!(events[0].paths, vec![child.canonicalize().unwrap().join("changed.rs")]);
}

#[tokio::test]
async fn substitutions_after_cd_share_the_parent_project_epoch() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    std::fs::create_dir(workspace.path().join("src")).unwrap();
    let recorded = Arc::new(Mutex::new(Vec::new()));
    let runtime = runtime(recorded.clone());
    let project = runtime.open_project(workspace.path()).await.unwrap();
    let mut subscription = project.broker().subscribe();

    let result = runtime.execute(request(
        "cd src; echo \"$(touch inner.rs)\"; touch outer.rs",
        workspace.path(), state.path(),
    )).await.unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(project.broker().epoch(), 2);
    let inner = subscription.try_recv().unwrap();
    let outer = subscription.try_recv().unwrap();
    assert_eq!(inner.paths[0].path, Path::new("src/inner.rs"));
    assert_eq!(outer.paths[0].path, Path::new("src/outer.rs"));
    assert_eq!((inner.epoch, outer.epoch), (1, 2));
    assert_ne!(inner.operation_id, outer.operation_id);
}
