use async_trait::async_trait;
use flint_core::{ErrorCode, Steer};
use flint_runtime::evidence::EvidenceEvent;
use flint_runtime::{
    AuthorizationRequest, CapabilityGrant, CapabilityProbe, CapabilityRequest,
    CapabilityResolution, CapabilityResolver, EventSink, EvidenceSink, ExecutionLimits, ExecutionOutcome,
    ExecutionRequest, FlintRuntime, HostError, LocalHost, LocalHostOptions, PolicyDecision,
    PolicyEngine, RuntimeEvent, WorkspaceMutationEvent, WorkspaceMutationSink,
};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::io::Read;
use std::path::Path;
use std::sync::{Arc, Mutex};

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

struct RecordingResolver {
    requests: Arc<Mutex<Vec<CapabilityRequest>>>,
    resolution: CapabilityResolution,
}

#[async_trait]
impl CapabilityResolver for RecordingResolver {
    async fn resolve(&self, request: CapabilityRequest) -> Result<CapabilityResolution, HostError> {
        self.requests.lock().unwrap().push(request);
        Ok(self.resolution.clone())
    }

    /// C15: report the canned evidence without recording a request.
    fn probe(&self, command: &str) -> CapabilityProbe {
        match &self.resolution {
            CapabilityResolution::Granted(grant) if grant.command == command => {
                CapabilityProbe::Granted
            }
            CapabilityResolution::KnownUnavailable(request) if request.command == command => {
                CapabilityProbe::KnownUnavailable
            }
            CapabilityResolution::Denied { .. } => CapabilityProbe::Denied,
            _ => CapabilityProbe::Unknown,
        }
    }
}

    /// C15: a resolver that grants an explicit SET of commands and reports
    /// everything else as unknown, so a test can prove the
    /// destination-actionability gate for more than one command at a time.
    /// `probe` is a pure lookup that records nothing, which is exactly what
    /// the gate requires: probing must never fabricate a capability request.
    struct MultiGrantResolver {
        requests: Arc<Mutex<Vec<CapabilityRequest>>>,
        granted: BTreeSet<String>,
    }

    #[async_trait]
    impl CapabilityResolver for MultiGrantResolver {
        async fn resolve(
            &self,
            request: CapabilityRequest,
        ) -> Result<CapabilityResolution, HostError> {
            self.requests.lock().unwrap().push(request.clone());
            Ok(if self.granted.contains(&request.command) {
                CapabilityResolution::Granted(CapabilityGrant {
                    command: request.command,
                    executable: std::env::current_exe().unwrap(),
                    sha256: file_sha256(&std::env::current_exe().unwrap()),
                    environment: BTreeMap::from([(
                        "FLINT_EXTERNAL_PROBE".to_string(),
                        "1".to_string(),
                    )]),
                })
            } else {
                CapabilityResolution::Unknown
            })
        }

        fn probe(&self, command: &str) -> CapabilityProbe {
            if self.granted.contains(command) {
                CapabilityProbe::Granted
            } else {
                CapabilityProbe::Unknown
            }
        }
    }

struct ProbeMatrixResolver {
    requests: Arc<Mutex<Vec<CapabilityRequest>>>,
    granted: BTreeSet<String>,
    known_unavailable: BTreeSet<String>,
    denied: BTreeSet<String>,
}

#[async_trait]
impl CapabilityResolver for ProbeMatrixResolver {
    async fn resolve(&self, request: CapabilityRequest) -> Result<CapabilityResolution, HostError> {
        self.requests.lock().unwrap().push(request.clone());
        if self.denied.contains(&request.command) {
            return Ok(CapabilityResolution::Denied {
                reason: format!("{} denied by user", request.command),
            });
        }
        if self.granted.contains(&request.command) {
            let executable = std::env::current_exe().unwrap();
            return Ok(CapabilityResolution::Granted(CapabilityGrant {
                command: request.command,
                executable: executable.clone(),
                sha256: file_sha256(&executable),
                environment: BTreeMap::from([(
                    "FLINT_EXTERNAL_PROBE".to_string(),
                    "1".to_string(),
                )]),
            }));
        }
        if self.known_unavailable.contains(&request.command) {
            return Ok(CapabilityResolution::KnownUnavailable(request));
        }
        Ok(CapabilityResolution::Unknown)
    }

    fn probe(&self, command: &str) -> CapabilityProbe {
        if self.denied.contains(command) {
            CapabilityProbe::Denied
        } else if self.granted.contains(command) {
            CapabilityProbe::Granted
        } else if self.known_unavailable.contains(command) {
            CapabilityProbe::KnownUnavailable
        } else {
            CapabilityProbe::Unknown
        }
    }
}

struct RecordingPolicy {
    requests: Arc<Mutex<Vec<AuthorizationRequest>>>,
    decision: PolicyDecision,
}

#[async_trait]
impl PolicyEngine for RecordingPolicy {
    async fn evaluate(&self, request: AuthorizationRequest) -> Result<PolicyDecision, HostError> {
        self.requests.lock().unwrap().push(request);
        Ok(self.decision.clone())
    }
}

struct RecordingEvidence(Arc<Mutex<Vec<EvidenceEvent>>>);

#[async_trait]
impl EvidenceSink for RecordingEvidence {
    async fn append(&self, event: EvidenceEvent) -> Result<(), HostError> {
        self.0.lock().unwrap().push(event);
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

struct RecordingEvents(Arc<Mutex<Vec<RuntimeEvent>>>);

#[async_trait]
impl EventSink for RecordingEvents {
    async fn emit(&self, event: RuntimeEvent) -> Result<(), HostError> {
        self.0.lock().unwrap().push(event);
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

fn runtime(
    policy: RecordingPolicy,
    resolver: RecordingResolver,
    evidence: Arc<Mutex<Vec<EvidenceEvent>>>,
) -> FlintRuntime {
    build_runtime(policy, resolver, evidence)
}

fn build_runtime(
    policy: RecordingPolicy,
    resolver: impl CapabilityResolver + 'static,
    evidence: Arc<Mutex<Vec<EvidenceEvent>>>,
) -> FlintRuntime {
    build_runtime_with_preference(policy, resolver, evidence, Default::default())
}

/// The same runtime, but carrying trusted C15 preference evidence.
fn build_runtime_with_preference(
    policy: RecordingPolicy,
    resolver: impl CapabilityResolver + 'static,
    evidence: Arc<Mutex<Vec<EvidenceEvent>>>,
    preference: flint_runtime::preference::PreferenceContext,
) -> FlintRuntime {
    FlintRuntime::builder()
        .policy_engine(Arc::new(policy))
        .capability_resolver(Arc::new(resolver))
        .evidence_sink(Arc::new(RecordingEvidence(evidence)))
        .event_sink(Arc::new(NoopEvents))
        .mutation_sink(Arc::new(NoopMutations))
        .preference(preference)
        .build()
        .unwrap()
}

#[tokio::test]
async fn unknown_command_consults_the_capability_resolver() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let evidence = Arc::new(Mutex::new(Vec::new()));
    let runtime = runtime(
        RecordingPolicy {
            requests: Arc::new(Mutex::new(Vec::new())),
            decision: PolicyDecision::Allow,
        },
        RecordingResolver {
            requests: requests.clone(),
            resolution: CapabilityResolution::Unknown,
        },
        evidence.clone(),
    );

    let result = runtime
        .execute(request("missing-tool", workspace.path(), state.path()))
        .await
        .unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Denied);
    let error = result.runtime_error.unwrap();
    assert_eq!(error.code, ErrorCode::CapabilityUnknown);
    assert_eq!(error.steer.unwrap().kind, "unknown_command");
    assert_eq!(requests.lock().unwrap()[0].command, "missing-tool");
    assert_eq!(result.evidence, *evidence.lock().unwrap());
    assert_eq!(result.evidence[0].kind, "capability_resolution");
    assert_eq!(
        result.evidence[0].fields.get("resolution"),
        Some(&serde_json::Value::String("unknown".into()))
    );

    let xargs_result = runtime
        .execute(request(
            "printf x | xargs missing-tool",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    assert_eq!(xargs_result.outcome, ExecutionOutcome::Denied);
    let error = xargs_result.runtime_error.unwrap();
    assert_eq!(error.code, ErrorCode::CapabilityUnknown);
    assert_eq!(error.steer.unwrap().kind, "unknown_command");
    assert_eq!(requests.lock().unwrap()[1].command, "missing-tool");
}

#[tokio::test]
async fn unknown_commands_keep_diagnostics_across_dispatch_routes() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let resolver_requests = Arc::new(Mutex::new(Vec::new()));
    let policy_requests = Arc::new(Mutex::new(Vec::new()));
    let runtime = runtime(
        RecordingPolicy {
            requests: policy_requests.clone(),
            decision: PolicyDecision::Deny {
                code: ErrorCode::PolicyDenied,
                reason: "policy must not classify an unknown command".into(),
                steer: None,
            },
        },
        RecordingResolver {
            requests: resolver_requests.clone(),
            resolution: CapabilityResolution::Unknown,
        },
        Arc::new(Mutex::new(Vec::new())),
    );

    for script in [
        "missing-tool",
        "echo ok && missing-tool",
        "printf x | missing-tool",
        "echo $(missing-tool)",
        "name=missing-tool; $name file",
        "printf x | xargs missing-tool",
    ] {
        let result = runtime
            .execute(request(script, workspace.path(), state.path()))
            .await
            .unwrap();
        assert_eq!(result.outcome, ExecutionOutcome::Denied, "{script}");
        let error = result.runtime_error.unwrap();
        assert_eq!(error.code, ErrorCode::CapabilityUnknown, "{script}");
        let steer = error.steer.unwrap();
        assert_eq!(steer.kind, "unknown_command", "{script}");
        assert_eq!(steer.details.get("command").map(String::as_str), Some("missing-tool"));
        // CD's executed C56 g3 envelope: the unknown-command refusal
        // carries NO construct marker (observed construct empty for
        // `cls`; the C15-era "command" tag was ST-side taxonomy).
        assert_eq!(error.construct.as_deref(), None, "{script}");

        assert!(
            result
                .evidence
                .iter()
                .all(|event| event.kind != "authorization_decision"),
            "{script}"
        );
    }

    // The executed capshape probe pinned [[ as a THIRD refusal family,
    // earlier than both the name-shape denial and the unknown fallback:
    // a shell-conditional head refuses as UnsupportedConstruct.
    {
        let result = runtime
            .execute(request("[[ -f file ]]", workspace.path(), state.path()))
            .await
            .unwrap();
        let error = result.runtime_error.unwrap();
        assert_eq!(error.code, ErrorCode::UnsupportedConstruct);
        assert_eq!(error.message, "Flint does not support shell conditional expressions");
    }

    assert!(policy_requests.lock().unwrap().is_empty());
    assert_eq!(
        resolver_requests
            .lock()
            .unwrap()
            .iter()
            .map(|request| request.command.as_str())
            .collect::<Vec<_>>(),
        ["missing-tool"; 6]
    );
}

#[tokio::test]
async fn known_unavailable_host_capabilities_still_request_a_grant() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let evidence = Arc::new(Mutex::new(Vec::new()));
    let runtime = runtime(
        RecordingPolicy {
            requests: Arc::new(Mutex::new(Vec::new())),
            decision: PolicyDecision::Allow,
        },
        RecordingResolver {
            requests: requests.clone(),
            resolution: CapabilityResolution::KnownUnavailable(CapabilityRequest {
                execution_id: String::new(),
                command: "known-tool".into(),
            }),
        },
        evidence.clone(),
    );

    let result = runtime
        .execute(request("known-tool", workspace.path(), state.path()))
        .await
        .unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Denied);
    let error = result.runtime_error.unwrap();
    assert_eq!(error.code, ErrorCode::CapabilityRequired);
    let steer = error.steer.unwrap();
    assert_eq!(steer.kind, "request_capability");
    assert_eq!(steer.details.get("command").map(String::as_str), Some("known-tool"));
    assert_eq!(requests.lock().unwrap()[0].command, "known-tool");
    assert_eq!(result.evidence, *evidence.lock().unwrap());
    assert_eq!(result.evidence[0].kind, "capability_resolution");
    assert_eq!(
        result.evidence[0].fields.get("resolution"),
        Some(&serde_json::Value::String("known_unavailable".into()))
    );

    let xargs_result = runtime
        .execute(request(
            "printf x | xargs known-tool",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    assert_eq!(xargs_result.outcome, ExecutionOutcome::Denied);
    let error = xargs_result.runtime_error.unwrap();
    assert_eq!(error.code, ErrorCode::CapabilityRequired);
    let steer = error.steer.unwrap();
    assert_eq!(steer.kind, "request_capability");
    assert_eq!(steer.details.get("command").map(String::as_str), Some("known-tool"));
    assert!(
        xargs_result
            .evidence
            .iter()
            .all(|event| event.kind != "authorization_decision")
    );
    assert_eq!(requests.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn unsupported_shell_commands_never_reach_capability_resolution() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let policy_requests = Arc::new(Mutex::new(Vec::new()));
    let runtime = runtime(
        RecordingPolicy {
            requests: policy_requests.clone(),
            decision: PolicyDecision::Deny {
                code: ErrorCode::PolicyDenied,
                reason: "policy must not classify unsupported syntax".into(),
                steer: None,
            },
        },
        RecordingResolver {
            requests: requests.clone(),
            resolution: CapabilityResolution::Granted(CapabilityGrant {
                command: "source".into(),
                executable: workspace.path().join("never-run"),
                sha256: "0".repeat(64),
                environment: BTreeMap::new(),
            }),
        },
        Arc::new(Mutex::new(Vec::new())),
    );

    // C56: the PowerShell refusals carry the cmdlet construct CD's executed
    // reference observed (h1-h5), not the generic "command" construct.
    for (script, steer_kind, suggested_command, construct) in [
        ("command -v cargo", "unsupported_construct", None, "command"),
        ("echo ok && read value", "unsupported_construct", None, "command"),
        ("printf x | read value", "unsupported_construct", None, "command"),
        ("[[ -f file ]]", "unsupported_construct", None, "command"),
        ("eval 'echo ok'", "unsupported_construct", None, "command"),
        ("set -e", "unsupported_construct", None, "command"),
        ("source file", "unsupported_construct", None, "command"),
        ("name=source; $name file", "unsupported_construct", None, "command"),
        ("echo $(source file)", "unsupported_construct", None, "command"),
        ("printf x | xargs source file", "unsupported_construct", None, "command"),
        (
            "printf x | xargs Get-ChildItem",
            "unsupported_construct",
            Some("ls"),
            "PowerShell cmdlet Get-ChildItem",
        ),
        (
            "Get-ChildItem src",
            "unsupported_construct",
            Some("ls"),
            "PowerShell cmdlet Get-ChildItem",
        ),
        (
            "get-childitem src",
            "unsupported_construct",
            Some("ls"),
            "PowerShell cmdlet get-childitem",
        ),
        ("FOREACH-OBJECT", "unsupported_construct", None, "PowerShell cmdlet FOREACH-OBJECT"),
        ("GET-CONTENT file", "unsupported_construct", Some("cat"), "PowerShell cmdlet GET-CONTENT"),
        ("gEt-DaTe", "unsupported_construct", None, "PowerShell cmdlet gEt-DaTe"),
        ("GET-LOCATION", "unsupported_construct", Some("pwd"), "PowerShell cmdlet GET-LOCATION"),
        ("OUT-STRING", "unsupported_construct", None, "PowerShell cmdlet OUT-STRING"),
        ("SELECT-OBJECT", "unsupported_construct", None, "PowerShell cmdlet SELECT-OBJECT"),
        ("select-string needle", "unsupported_construct", Some("grep"), "PowerShell cmdlet select-string"),
        ("START-PROCESS tool", "unsupported_construct", None, "PowerShell cmdlet START-PROCESS"),
        ("echo ok && GET-LOCATION", "unsupported_construct", Some("pwd"), "PowerShell cmdlet GET-LOCATION"),
        (
            "printf x | xargs Select-String needle",
            "unsupported_construct",
            Some("grep"),
            "PowerShell cmdlet Select-String",
        ),
        (
            "printf x | xargs ForEach-Object",
            "unsupported_construct",
            None,
            "PowerShell cmdlet ForEach-Object",
        ),
    ] {
        let result = runtime
            .execute(request(script, workspace.path(), state.path()))
            .await
            .unwrap();
        assert_eq!(result.outcome, ExecutionOutcome::Failed, "{script}");
        let error = result.runtime_error.unwrap();
        assert_eq!(error.code, ErrorCode::UnsupportedConstruct, "{script}");
        let steer = error.steer.unwrap();
        assert_eq!(steer.kind, steer_kind, "{script}");
        assert_eq!(steer.command.as_deref(), suggested_command, "{script}");
        if suggested_command.is_none() {
            assert_eq!(
                steer.details.get("supportedAlternative").map(String::as_str),
                Some("rewrite using Flint's supported shell subset"),
                "{script}"
            );
        }
        assert_eq!(error.construct.as_deref(), Some(construct), "{script}");
        assert!(
            result
                .evidence
                .iter()
                .all(|event| event.kind != "capability_resolution"
                    && event.kind != "authorization_decision"),
            "{script}"
        );
        assert!(requests.lock().unwrap().is_empty(), "{script}");
    }
    assert!(policy_requests.lock().unwrap().is_empty());
}

#[tokio::test]
async fn c15_classification_precedes_redirection_policy() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let policy_requests = Arc::new(Mutex::new(Vec::new()));
    let resolver_requests = Arc::new(Mutex::new(Vec::new()));
    let runtime = runtime(
        RecordingPolicy {
            requests: policy_requests.clone(),
            decision: PolicyDecision::Deny {
                code: ErrorCode::PolicyDenied,
                reason: "fixture policy denial".into(),
                steer: None,
            },
        },
        RecordingResolver {
            requests: resolver_requests.clone(),
            resolution: CapabilityResolution::Unknown,
        },
        Arc::new(Mutex::new(Vec::new())),
    );

    for (script, outcome, code, steer_kind, suggested_command) in [
        (
            "source file > denied.out",
            ExecutionOutcome::Failed,
            ErrorCode::UnsupportedConstruct,
            "unsupported_construct",
            None,
        ),
        (
            "Get-Content file > denied.out",
            ExecutionOutcome::Failed,
            ErrorCode::UnsupportedConstruct,
            "unsupported_construct",
            Some("cat"),
        ),
        // C56: `dir` is an owned builtin now, so the redirection policy is
        // what denies it -- the classification-precedes-redirection pin
        // survives for the still-refused heads above.
        (
            "dir > denied.out",
            ExecutionOutcome::Denied,
            ErrorCode::PolicyDenied,
            "policy_denial",
            None,
        ),
        (
            "frobnicate-3000 > denied.out",
            ExecutionOutcome::Denied,
            ErrorCode::CapabilityUnknown,
            "unknown_command",
            None,
        ),
        (
            "NewTool.exe > denied.out",
            ExecutionOutcome::Denied,
            ErrorCode::CapabilityUnknown,
            "unknown_command",
            None,
        ),
    ] {
        let result = runtime
            .execute(request(script, workspace.path(), state.path()))
            .await
            .unwrap();
        assert_eq!(result.outcome, outcome, "{script}");
        let error = result.runtime_error.unwrap();
        assert_eq!(error.code, code, "{script}");
        match error.steer {
            Some(steer) => {
                assert_eq!(steer.kind, steer_kind, "{script}");
                assert_eq!(steer.command.as_deref(), suggested_command, "{script}");
            }
            None => assert!(
                suggested_command.is_none(),
                "{script}: unexpected steer-less refusal"
            ),
        }
    }

    // C56: the owned dir redirection DOES consult the policy -- the refused
    // heads above still never reach it.
    assert_eq!(policy_requests.lock().unwrap().len(), 1);
    assert_eq!(
        resolver_requests
            .lock()
            .unwrap()
            .iter()
            .map(|request| request.command.as_str())
            .collect::<Vec<_>>(),
        // C56 supplement (receipt a9eaff0b): the resolver receives the
        // CANONICAL head -- CD's executor lowercases before resolve
        // (executor.rs:2702). The C15 executed rows are unaffected:
        // unconfigured names are unknown in every spelling.
        ["frobnicate-3000", "newtool.exe"]
    );
}

#[tokio::test]
async fn unconfigured_local_commands_are_unknown_even_when_capitalized() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    // Controlled PATH as in CD's C15 probe: the casing pins are about name
    // classification, not about this machine's installed binaries.
    let host = LocalHost::open_with_path_entries(
        LocalHostOptions {
            workspace_root: workspace.path().into(),
            state_root: state.path().into(),
            noninteractive: true,
        },
        Some(Vec::new()),
    )
    .await
    .unwrap();

    for script in [
        "NewTool",
        "newtool",
        "NeW-ToOl",
        "NewTool.exe",
        "frobnicate-3000",
        "FROBNICATE-3000",
        "frobnicate-3000.exe",
        "powershell.exe -NoProfile -Command \"Get-ChildItem\"",
        // The PowerShell host is an external candidate whatever its casing or
        // executable suffix; only the cmdlet HEADS are compatibility forms.
        "powershell -NoProfile -Command \"Get-ChildItem\"",
        "POWERSHELL.EXE -NoProfile -Command \"Get-ChildItem\"",
        "PWSH.EXE -NoProfile -Command \"Get-ChildItem\"",
    ] {
        let result = host
            .runtime()
            .execute(request(script, workspace.path(), state.path()))
            .await
            .unwrap();
        assert_eq!(result.outcome, ExecutionOutcome::Denied, "{script}");
        let error = result.runtime_error.unwrap();
        assert_eq!(error.code, ErrorCode::CapabilityUnknown, "{script}");
        assert_eq!(error.steer.unwrap().kind, "unknown_command", "{script}");
    }
}

#[tokio::test]
async fn external_process_denial_preserves_cwd_and_steer() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let policy_requests = Arc::new(Mutex::new(Vec::new()));
    let evidence = Arc::new(Mutex::new(Vec::new()));
    let steer = Steer::new("unsupported_construct").command("grep");
    let runtime = runtime(
        RecordingPolicy {
            requests: policy_requests.clone(),
            decision: PolicyDecision::Deny {
                code: ErrorCode::PolicyDenied,
                reason: "opaque process denied".into(),
                steer: Some(steer.clone()),
            },
        },
        RecordingResolver {
            requests: Arc::new(Mutex::new(Vec::new())),
            resolution: CapabilityResolution::Granted(CapabilityGrant {
                command: "tool".into(),
                executable: workspace.path().join("tool"),
                sha256: "0".repeat(64),
                environment: BTreeMap::new(),
            }),
        },
        evidence,
    );

    let result = runtime
        .execute(request("tool", workspace.path(), state.path()))
        .await
        .unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Denied);
    let error = result.runtime_error.unwrap();
    assert_eq!(error.code, ErrorCode::PolicyDenied);
    assert_eq!(error.steer, Some(steer));
    assert!(matches!(
        &policy_requests.lock().unwrap()[0],
        AuthorizationRequest::ExternalProcess { cwd, .. } if cwd == workspace.path()
    ));
}

#[tokio::test]
async fn local_host_persists_execution_evidence() {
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
        .execute(request("echo ready", workspace.path(), state.path()))
        .await
        .unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(result.evidence.len(), 1);
    assert_eq!(result.evidence[0].kind, "command_finished");
    let persisted = std::fs::read_to_string(state.path().join("evidence/events.jsonl")).unwrap();
    let event: EvidenceEvent = serde_json::from_str(persisted.trim()).unwrap();
    assert_eq!(event, result.evidence[0]);
}

#[tokio::test]
async fn host_event_sink_observes_the_complete_execution_lifecycle() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let events = Arc::new(Mutex::new(Vec::new()));
    let runtime = FlintRuntime::builder()
        .policy_engine(Arc::new(RecordingPolicy {
            requests: Arc::new(Mutex::new(Vec::new())),
            decision: PolicyDecision::Allow,
        }))
        .capability_resolver(Arc::new(RecordingResolver {
            requests: Arc::new(Mutex::new(Vec::new())),
            resolution: CapabilityResolution::Unknown,
        }))
        .evidence_sink(Arc::new(RecordingEvidence(Arc::new(
            Mutex::new(Vec::new()),
        ))))
        .event_sink(Arc::new(RecordingEvents(events.clone())))
        .mutation_sink(Arc::new(NoopMutations))
        .build()
        .unwrap();

    runtime
        .execute(request("echo ready", workspace.path(), state.path()))
        .await
        .unwrap();

    let events = events.lock().unwrap();
    assert!(matches!(events[0], RuntimeEvent::Started { .. }));
    assert!(matches!(events[1], RuntimeEvent::Evidence(_)));
    assert!(matches!(events[2], RuntimeEvent::Stdout { .. }));
    assert!(matches!(events[3], RuntimeEvent::Stderr { .. }));
    assert!(matches!(events[4], RuntimeEvent::Finished { .. }));
}

#[tokio::test]
async fn identical_requests_receive_distinct_execution_ids() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();

    let first = host
        .runtime()
        .execute(request("true", workspace.path(), state.path()))
        .await
        .unwrap();
    let second = host
        .runtime()
        .execute(request("true", workspace.path(), state.path()))
        .await
        .unwrap();

    assert_ne!(first.execution_id, second.execution_id);
    for id in [first.execution_id, second.execution_id] {
        assert_eq!(id.len(), 38);
        assert!(id.starts_with("flint-"));
        assert!(id[6..]
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase()));
    }
}

// C13: the granted-spawn path proves the resolve-authorize-swap identity
// stable -- the resolver's command, the authorized external process, and the
// spawned executable carry one identity end to end (the C13 ST -> CD
// invariant, capability spawn).
#[tokio::test]
async fn local_capability_registry_runs_a_pinned_external_process() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let executable = std::env::current_exe().unwrap();
    let registry = serde_json::json!({
        "schemaVersion": 1,
        "commands": {
            "NewTool": {
                "executable": executable,
                "sha256": file_sha256(&executable),
                "environment": { "FLINT_EXTERNAL_PROBE": "1" }
            }
        }
    });
    std::fs::write(
        state.path().join("capabilities-v1.json"),
        serde_json::to_vec(&registry).unwrap(),
    )
    .unwrap();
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
            "NewTool external_process_probe_child --exact --nocapture",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert!(String::from_utf8_lossy(&result.stdout.retained).contains("FLINT_EXTERNAL_PROCESS_OK"));
}

#[tokio::test]
async fn granted_external_process_runs_with_ordered_evidence() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let executable = std::env::current_exe().unwrap();
    let evidence = Arc::new(Mutex::new(Vec::new()));
    let runtime = runtime(
        RecordingPolicy {
            requests: Arc::new(Mutex::new(Vec::new())),
            decision: PolicyDecision::Allow,
        },
        RecordingResolver {
            requests: Arc::new(Mutex::new(Vec::new())),
            resolution: CapabilityResolution::Granted(CapabilityGrant {
                command: "tool".into(),
                executable: executable.clone(),
                sha256: file_sha256(&executable),
                environment: BTreeMap::from([("FLINT_EXTERNAL_PROBE".into(), "1".into())]),
            }),
        },
        evidence,
    );

    let result = runtime
        .execute(request(
            "tool external_process_probe_child --exact --nocapture",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(result.shell_exit_code, Some(0));
    assert!(String::from_utf8_lossy(&result.stdout.retained).contains("FLINT_EXTERNAL_PROCESS_OK"));
    assert_eq!(
        result
            .evidence
            .iter()
            .map(|event| event.sequence)
            .collect::<Vec<_>>(),
        [1, 2, 3]
    );
    assert_eq!(
        result
            .evidence
            .iter()
            .map(|event| event.kind.as_str())
            .collect::<Vec<_>>(),
        [
            "capability_resolution",
            "authorization_decision",
            "command_finished"
        ]
    );
}

#[tokio::test]
async fn c19_external_process_observes_shell_environment_and_cwd() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let child_cwd = workspace.path().join("Child Cwd");
    std::fs::create_dir_all(&child_cwd).unwrap();
    let executable = std::env::current_exe().unwrap();
    let runtime = runtime(
        RecordingPolicy {
            requests: Arc::new(Mutex::new(Vec::new())),
            decision: PolicyDecision::Allow,
        },
        RecordingResolver {
            requests: Arc::new(Mutex::new(Vec::new())),
            resolution: CapabilityResolution::Granted(CapabilityGrant {
                command: "tool".into(),
                executable: executable.clone(),
                sha256: file_sha256(&executable),
                environment: BTreeMap::from([
                    ("FLINT_C19_PROBE".into(), "1".into()),
                    ("FLINT_C19_OVERRIDE".into(), "capability".into()),
                    ("FLINT_C19_GRANT_ONLY".into(), "grant".into()),
                    ("PATH".into(), "capability-path".into()),
                ]),
            }),
        },
        Arc::new(Mutex::new(Vec::new())),
    );
    let mut execution = request(
        "FLINT_C19_PREFIX=command tool external_process_probe_child --exact --nocapture",
        &child_cwd,
        state.path(),
    );
    execution.environment = BTreeMap::from([
        ("FLINT_C19_BASE".into(), "request".into()),
        ("FLINT_C19_EMPTY".into(), String::new()),
        ("FLINT_C19_OVERRIDE".into(), "request".into()),
        ("PATH".into(), "hostile-request-path".into()),
    ]);

    let result = runtime.execute(execution).await.unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Completed, "{:?}", result.runtime_error);
    let output = String::from_utf8_lossy(&result.stdout.retained);
    let report = c19_report(&output);
    assert_eq!(
        Path::new(report["cwd"].as_str().unwrap()).canonicalize().unwrap(),
        child_cwd.canonicalize().unwrap()
    );
    assert_eq!(
        Path::new(report["cwd"].as_str().unwrap()).file_name().unwrap(),
        "Child Cwd"
    );
    assert_eq!(
        report["argv"],
        serde_json::json!(["external_process_probe_child", "--exact", "--nocapture"])
    );
    assert_eq!(report["env"]["FLINT_C19_BASE"], "request");
    assert_eq!(report["env"]["FLINT_C19_EMPTY"], "");
    assert!(report["env"]["FLINT_C19_MISSING"].is_null());
    assert_eq!(report["env"]["FLINT_C19_PREFIX"], "command");
    assert_eq!(report["env"]["FLINT_C19_OVERRIDE"], "capability");
    assert_eq!(report["env"]["FLINT_C19_GRANT_ONLY"], "grant");
    assert_eq!(report["env"]["PATH"], "capability-path");
}

#[tokio::test]
async fn c19_shell_environment_reaches_pipeline_substitution_and_xargs_children() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let executable = std::env::current_exe().unwrap();
    let runtime = runtime(
        RecordingPolicy {
            requests: Arc::new(Mutex::new(Vec::new())),
            decision: PolicyDecision::Allow,
        },
        RecordingResolver {
            requests: Arc::new(Mutex::new(Vec::new())),
            resolution: CapabilityResolution::Granted(CapabilityGrant {
                command: "tool".into(),
                executable: executable.clone(),
                sha256: file_sha256(&executable),
                environment: BTreeMap::from([
                    ("FLINT_C19_PROBE".into(), "1".into()),
                    ("PATH".into(), "capability-path".into()),
                ]),
            }),
        },
        Arc::new(Mutex::new(Vec::new())),
    );

    for (script, expected) in [
        (
            "FLINT_C19_PREFIX=pipeline tool external_process_probe_child --exact --nocapture | cat",
            "pipeline",
        ),
        (
            "echo \"$(FLINT_C19_PREFIX=substitution tool external_process_probe_child --exact --nocapture)\"",
            "substitution",
        ),
        (
            "printf 'external_process_probe_child --exact --nocapture' | FLINT_C19_PREFIX=xargs xargs tool",
            "xargs",
        ),
    ] {
        let result = runtime
            .execute(request(script, workspace.path(), state.path()))
            .await
            .unwrap();
        assert_eq!(result.outcome, ExecutionOutcome::Completed, "{script}: {:?}", result.runtime_error);
        let output = String::from_utf8_lossy(&result.stdout.retained);
        let report = c19_report(&output);
        assert_eq!(report["env"]["FLINT_C19_PREFIX"], expected, "{script}");
        assert_eq!(
            Path::new(report["cwd"].as_str().unwrap()).canonicalize().unwrap(),
            workspace.path().canonicalize().unwrap(),
            "{script}"
        );
    }
}

#[tokio::test]
async fn c19_export_and_unset_handoffs_reach_external_processes() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let runtime = build_runtime(
        RecordingPolicy {
            requests: Arc::new(Mutex::new(Vec::new())),
            decision: PolicyDecision::Allow,
        },
        MultiGrantResolver {
            requests,
            granted: BTreeSet::from(["tool".to_string()]),
        },
        Arc::new(Mutex::new(Vec::new())),
    );
    let mut execution = request(
        "export FLINT_C19_EXPORTED=exported; unset FLINT_C19_REMOVE; tool external_process_probe_child --exact --nocapture",
        workspace.path(),
        state.path(),
    );
    execution.environment = BTreeMap::from([
        ("FLINT_C19_PROBE".into(), "1".into()),
        ("FLINT_C19_REMOVE".into(), "remove-me".into()),
    ]);

    let result = runtime.execute(execution).await.unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Completed, "{:?}", result.runtime_error);
    let output = String::from_utf8_lossy(&result.stdout.retained);
    let report = c19_report(&output);
    assert_eq!(report["env"]["FLINT_C19_EXPORTED"], "exported", "report: {report}");
    assert!(report["env"]["FLINT_C19_REMOVE"].is_null());
}

#[tokio::test]
async fn c19_request_path_does_not_execute_an_ungranted_program() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let path_dir = tempfile::tempdir().unwrap();
    let executable = std::env::current_exe().unwrap();
    let hostile_name = if cfg!(windows) { "ambient-tool.exe" } else { "ambient-tool" };
    let hostile_executable = path_dir.path().join(hostile_name);
    std::fs::copy(&executable, &hostile_executable).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&hostile_executable, std::fs::Permissions::from_mode(0o755)).unwrap();
    }
    let requests = Arc::new(Mutex::new(Vec::new()));
    let runtime = runtime(
        RecordingPolicy {
            requests: Arc::new(Mutex::new(Vec::new())),
            decision: PolicyDecision::Allow,
        },
        RecordingResolver {
            requests: requests.clone(),
            resolution: CapabilityResolution::Unknown,
        },
        Arc::new(Mutex::new(Vec::new())),
    );
    let mut execution = request(
        &format!("{hostile_name} external_process_probe_child --exact --nocapture"),
        workspace.path(),
        state.path(),
    );
    execution.environment = BTreeMap::from([
        ("FLINT_C19_PROBE".into(), "1".into()),
        ("PATH".into(), path_dir.path().to_string_lossy().into_owned()),
    ]);

    let result = runtime.execute(execution).await.unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Denied);
    assert_eq!(result.runtime_error.unwrap().code, ErrorCode::CapabilityUnknown);
    assert!(!String::from_utf8_lossy(&result.stdout.retained).contains("FLINT_C19_REPORT="));
    assert_eq!(requests.lock().unwrap()[0].command, hostile_name);
}

#[tokio::test]
async fn capability_digest_drift_fails_before_spawn() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let executable = std::env::current_exe().unwrap();
    let runtime = runtime(
        RecordingPolicy {
            requests: Arc::new(Mutex::new(Vec::new())),
            decision: PolicyDecision::Allow,
        },
        RecordingResolver {
            requests: Arc::new(Mutex::new(Vec::new())),
            resolution: CapabilityResolution::Granted(CapabilityGrant {
                command: "tool".into(),
                executable,
                sha256: "0".repeat(64),
                environment: BTreeMap::from([("FLINT_EXTERNAL_PROBE".into(), "1".into())]),
            }),
        },
        Arc::new(Mutex::new(Vec::new())),
    );

    let result = runtime
        .execute(request(
            "tool external_process_probe_child --exact --nocapture",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Failed);
    assert_eq!(
        result.runtime_error.unwrap().code,
        ErrorCode::CapabilityDrift
    );
}

#[tokio::test]
async fn external_output_limit_terminates_the_producer() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let executable = std::env::current_exe().unwrap();
    let runtime = runtime(
        RecordingPolicy {
            requests: Arc::new(Mutex::new(Vec::new())),
            decision: PolicyDecision::Allow,
        },
        RecordingResolver {
            requests: Arc::new(Mutex::new(Vec::new())),
            resolution: CapabilityResolution::Granted(CapabilityGrant {
                command: "tool".into(),
                executable: executable.clone(),
                sha256: file_sha256(&executable),
                environment: BTreeMap::from([("FLINT_OUTPUT_PROBE".into(), "1".into())]),
            }),
        },
        Arc::new(Mutex::new(Vec::new())),
    );
    let mut execution = request(
        "tool external_process_output_flood_child --exact --nocapture",
        workspace.path(),
        state.path(),
    );
    execution.limits.combined_observed_bytes = 1024;

    let result = runtime.execute(execution).await.unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Failed);
    assert!(result.stdout.observed_bytes > 1024);
    assert_eq!(
        result.runtime_error.unwrap().code,
        ErrorCode::OutputLimitExceeded
    );
}

// C16: cancellation, timeout, and the output limit terminate the whole
// external process tree -- no descendant survives the owning execution
// (the C16 ST -> CD invariant, process execution).
#[tokio::test]
async fn cancellation_terminates_the_external_process_tree() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let executable = std::env::current_exe().unwrap();
    let ready = workspace.path().join("descendant-ready");
    let escaped = workspace.path().join("descendant-escaped");
    let runtime = runtime(
        RecordingPolicy {
            requests: Arc::new(Mutex::new(Vec::new())),
            decision: PolicyDecision::Allow,
        },
        RecordingResolver {
            requests: Arc::new(Mutex::new(Vec::new())),
            resolution: CapabilityResolution::Granted(CapabilityGrant {
                command: "tool".into(),
                executable: executable.clone(),
                sha256: file_sha256(&executable),
                environment: BTreeMap::from([(
                    "FLINT_TREE_PROBE".into(),
                    workspace.path().to_string_lossy().into_owned(),
                )]),
            }),
        },
        Arc::new(Mutex::new(Vec::new())),
    );
    let handle = runtime
        .start(request(
            "tool external_process_tree_parent --exact --nocapture",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();

    for _ in 0..100 {
        if ready.exists() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    assert!(
        ready.exists(),
        "process-tree probe did not start its descendant"
    );
    handle.cancel();
    let result = handle.wait().await.unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Cancelled);
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    assert!(
        !escaped.exists(),
        "descendant survived cancellation and escaped the Flint-owned process tree"
    );
}

#[tokio::test]
async fn timeout_terminates_the_external_process_tree() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let executable = std::env::current_exe().unwrap();
    let escaped = workspace.path().join("descendant-escaped");
    let runtime = runtime(
        RecordingPolicy {
            requests: Arc::new(Mutex::new(Vec::new())),
            decision: PolicyDecision::Allow,
        },
        RecordingResolver {
            requests: Arc::new(Mutex::new(Vec::new())),
            resolution: CapabilityResolution::Granted(CapabilityGrant {
                command: "tool".into(),
                executable: executable.clone(),
                sha256: file_sha256(&executable),
                environment: BTreeMap::from([(
                    "FLINT_TREE_PROBE".into(),
                    workspace.path().to_string_lossy().into_owned(),
                )]),
            }),
        },
        Arc::new(Mutex::new(Vec::new())),
    );
    let mut execution = request(
        "tool external_process_tree_parent --exact --nocapture",
        workspace.path(),
        state.path(),
    );
    execution.limits.timeout = std::time::Duration::from_millis(500);

    let result = runtime.execute(execution).await.unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::TimedOut);
    tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    assert!(
        !escaped.exists(),
        "descendant survived timeout and escaped the Flint-owned process tree"
    );
}

#[test]
fn external_process_probe_child() {
    if std::env::var_os("FLINT_EXTERNAL_PROBE").is_some() {
        println!("FLINT_EXTERNAL_PROCESS_OK");
    }
    if std::env::var_os("FLINT_C19_PROBE").is_some() {
        let keys = [
            "FLINT_C19_BASE",
            "FLINT_C19_EMPTY",
            "FLINT_C19_MISSING",
            "FLINT_C19_PREFIX",
            "FLINT_C19_EXPORTED",
            "FLINT_C19_REMOVE",
            "FLINT_C19_OVERRIDE",
            "FLINT_C19_GRANT_ONLY",
            "PATH",
        ];
        let env = keys
            .into_iter()
            .map(|key| (key, std::env::var(key).ok()))
            .collect::<BTreeMap<_, _>>();
        println!(
            "FLINT_C19_REPORT={}",
            serde_json::json!({
                "argv": std::env::args().skip(1).collect::<Vec<_>>(),
                "cwd": std::env::current_dir().unwrap().to_string_lossy(),
                "env": env,
            })
        );
    }
}

fn c19_report(output: &str) -> serde_json::Value {
    let report = output
        .lines()
        .find_map(|line| line.split_once("FLINT_C19_REPORT=").map(|(_, report)| report))
        .expect("controlled external process report");
    serde_json::from_str(report).unwrap()
}

#[test]
fn external_process_output_flood_child() {
    if std::env::var_os("FLINT_OUTPUT_PROBE").is_some() {
        use std::io::Write;
        let _ = std::io::stdout().write_all(&vec![b'x'; 1024 * 1024]);
    }
}

#[test]
#[allow(
    clippy::zombie_processes,
    reason = "the test parent must leave its descendant alive so the supervisor can terminate the tree"
)]
fn external_process_tree_parent() {
    let Some(root) = std::env::var_os("FLINT_TREE_PROBE") else {
        return;
    };
    let child = std::env::current_exe().unwrap();
    let _descendant = std::process::Command::new(child)
        .args(["external_process_tree_descendant", "--exact", "--nocapture"])
        .spawn()
        .unwrap();
    std::fs::write(Path::new(&root).join("descendant-ready"), b"ready").unwrap();
    std::thread::sleep(std::time::Duration::from_secs(60));
}

#[test]
fn external_process_tree_descendant() {
    let Some(root) = std::env::var_os("FLINT_TREE_PROBE") else {
        return;
    };
    std::thread::sleep(std::time::Duration::from_millis(1200));
    std::fs::write(Path::new(&root).join("descendant-escaped"), b"escaped").unwrap();
}

fn file_sha256(path: &Path) -> String {
    let mut file = std::fs::File::open(path).unwrap();
    let mut hasher = Sha256::new();
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let read = file.read(&mut buffer).unwrap();
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    format!("{:x}", hasher.finalize())
}

#[tokio::test]
async fn c56_dos_aliases_dispatch_as_owned_builtins() {
    // C56 executed reference (the_cave/convergence_reference/c56/): the
    // cmd.exe internal verbs are OWNED builtins now -- they dispatch through
    // FOUNDATION_BUILTINS, execute through their POSIX equivalents'
    // machinery, and never reach capability resolution. CD's matrix observed
    // the lowercase spellings; ST's registry match is case-sensitive, so an
    // uppercase spelling stays an ordinary external candidate (pinned in the
    // uppercase test below).
    for script in [
        "del file.txt",
        "erase file.txt",
        "copy a.txt b.txt",
        "move a.txt b.txt",
        "ren a.txt b.txt",
        "rename a.txt b.txt",
        "md sub",
        "dir",
        // Dispatch reachability is not limited to the first literal word.
        "echo ok && md sub2",
        "md sub3 | cat",
        "echo $(dir)",
        "verb=move; $verb a.txt c.txt",
        "printf file.txt | xargs del",
    ] {
        let workspace = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        std::fs::write(workspace.path().join("file.txt"), "data\n").unwrap();
        std::fs::write(workspace.path().join("a.txt"), "A\n").unwrap();
        std::fs::write(workspace.path().join("b.txt"), "B\n").unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let runtime = runtime(
            RecordingPolicy {
                requests: Arc::new(Mutex::new(Vec::new())),
                decision: PolicyDecision::Allow,
            },
            RecordingResolver {
                requests: requests.clone(),
                resolution: CapabilityResolution::Unknown,
            },
            Arc::new(Mutex::new(Vec::new())),
        );
        let result = runtime
            .execute(request(script, workspace.path(), state.path()))
            .await
            .unwrap();
        assert_eq!(result.outcome, ExecutionOutcome::Completed, "{script}");
        assert!(
            requests.lock().unwrap().is_empty(),
            "{script} reached the resolver"
        );
    }
}

#[tokio::test]
async fn uppercase_dos_spellings_dispatch_as_owned_builtins() {
    // C56 supplement (receipt a9eaff0b): CD's executor lowercases the head
    // before registry lookup (executor.rs:2702 `to_ascii_lowercase`), and the
    // executed supplement observed DEL, Del, DIR, and ECHO dispatching on
    // CD. The earlier ST-side case-sensitive registry pin was documented as
    // a contingency pending exactly this CD probe; it is superseded.
    // Uppercase spellings of OWNED heads dispatch; unconfigured words stay
    // unknown in every case (the C15 pin, unaffected).
    for (script, setup, verify) in [
        (
            "DEL file.txt",
            vec![("file.txt", "D\n")],
            vec![("file.txt", false)],
        ),
        (
            "Copy a.txt b.txt",
            vec![("a.txt", "A\n")],
            vec![("a.txt", true), ("b.txt", true)],
        ),
        ("MD sub", vec![], vec![("sub", true)]),
        ("DiR", vec![], vec![]),
    ] {
        let workspace = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        for (name, content) in &setup {
            std::fs::write(workspace.path().join(name), content).unwrap();
        }
        let requests = Arc::new(Mutex::new(Vec::new()));
        let runtime = runtime(
            RecordingPolicy {
                requests: Arc::new(Mutex::new(Vec::new())),
                decision: PolicyDecision::Allow,
            },
            RecordingResolver {
                requests: requests.clone(),
                resolution: CapabilityResolution::Unknown,
            },
            Arc::new(Mutex::new(Vec::new())),
        );
        let result = runtime
            .execute(request(script, workspace.path(), state.path()))
            .await
            .unwrap();
        assert_eq!(result.outcome, ExecutionOutcome::Completed, "{script}");
        assert!(result.runtime_error.is_none(), "{script}");
        assert!(
            requests.lock().unwrap().is_empty(),
            "{script}: owned dispatch must never consult the resolver"
        );
        for (name, exists) in &verify {
            assert_eq!(
                workspace.path().join(name).exists(),
                *exists,
                "{script}: {name}"
            );
        }
    }
}

#[tokio::test]
async fn findstr_dispatches_as_an_owned_grep_shim_in_every_spelling() {
    // C56 executed reference (the_cave/convergence_reference/c56/ a10-b4):
    // `findstr` is an owned grep shim (/I -> -i, /N -> -n) and must never
    // reach the resolver. C56 supplement (receipt a9eaff0b): the shim
    // matches in EVERY spelling -- CD's executor lowercases the head before
    // registry lookup (executor.rs:2702).
    // Owned half: the shim executes as grep; the resolver is never consulted.
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("f.txt"), "needle here\nsecond line\n").unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let runtime = runtime(
        RecordingPolicy {
            requests: Arc::new(Mutex::new(Vec::new())),
            decision: PolicyDecision::Allow,
        },
        RecordingResolver {
            requests: requests.clone(),
            resolution: CapabilityResolution::Unknown,
        },
        Arc::new(Mutex::new(Vec::new())),
    );
    let result = runtime
        .execute(request(
            "findstr needle f.txt",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(result.shell_exit_code, Some(0));
    assert_eq!(
        String::from_utf8_lossy(&result.stdout.retained),
        "needle here\n"
    );
    assert!(
        requests.lock().unwrap().is_empty(),
        "owned findstr must not reach the resolver"
    );

    // C56 supplement (receipt a9eaff0b): uppercase FINDSTR dispatches the
    // same owned shim -- CD's executor lowercases the head before registry
    // lookup (executor.rs:2702), so the shim matches in every spelling. The
    // resolver is never consulted.
    let result = runtime
        .execute(request(
            "FINDSTR /I needle f.txt",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Completed);
    assert_eq!(
        String::from_utf8_lossy(&result.stdout.retained),
        "needle here\n"
    );
    assert!(
        requests.lock().unwrap().is_empty(),
        "owned findstr must not reach the resolver in any spelling"
    );
}

#[tokio::test]
async fn granted_genuine_externals_run_whatever_their_spelling() {
    // Legitimate external programs stay eligible for explicit capability
    // resolution regardless of casing or executable suffix: `powershell.exe`
    // is a real host (never a refused cmdlet), `robocopy` is a real Windows
    // utility outside the builtin registry, and `Tool.exe` proves an
    // uppercase, suffixed registry name is not malformed metadata. (`sed` and
    // `awk` left this list in C57 and `findstr` in C56: owned builtins
    // outrank grants, pinned in the c15, c57 and c56 tests.)
    let executable = std::env::current_exe().unwrap();
    for command in ["powershell.exe", "robocopy", "Tool.exe"] {
        let workspace = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let registry = serde_json::json!({
            "schemaVersion": 1,
            "commands": {
                command: {
                    "executable": executable,
                    "sha256": file_sha256(&executable),
                    "environment": { "FLINT_EXTERNAL_PROBE": "1" }
                }
            }
        });
        std::fs::write(
            state.path().join("capabilities-v1.json"),
            serde_json::to_vec(&registry).unwrap(),
        )
        .unwrap();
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
                &format!("{command} external_process_probe_child --exact --nocapture"),
                workspace.path(),
                state.path(),
            ))
            .await
            .unwrap();

        assert_eq!(result.outcome, ExecutionOutcome::Completed, "{command}");
        assert!(
            String::from_utf8_lossy(&result.stdout.retained).contains("FLINT_EXTERNAL_PROCESS_OK"),
            "{command}"
        );
    }
}

#[tokio::test]
async fn malformed_capability_records_still_fail_validation() {
    // Structural registry validation must survive the classification work:
    // a non-lowercase digest is a genuinely malformed record and still
    // refuses to load. Name spelling is not validation — the granted-matrix
    // test proves uppercase and .exe-suffixed names load and run.
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let executable = std::env::current_exe().unwrap();
    let registry = serde_json::json!({
        "schemaVersion": 1,
        "commands": {
            "tool": {
                "executable": executable,
                "sha256": file_sha256(&executable).to_ascii_uppercase(),
            }
        }
    });
    std::fs::write(
        state.path().join("capabilities-v1.json"),
        serde_json::to_vec(&registry).unwrap(),
    )
    .unwrap();

    let error = match LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    {
        Ok(_) => panic!("a registry with an uppercase digest must fail validation"),
        Err(error) => error,
    };
    assert_eq!(error.code, flint_core::ErrorCode::InternalError);
    assert!(error.message.contains("lowercase SHA-256"), "{}", error.message);
}

/// C15 alias/redirect matrix, driven through the real production runtime.
///
/// For every reconciled family this pins:
/// - result class `UnsupportedConstruct` (a refusal, not a denial);
/// - steer kind `builtin_alias`, the same public name Code Dweller uses;
/// - an advertised destination that is a real path on BOTH sides;
/// - exactly ONE resolver request and ZERO policy requests, so the redirect
///   never fabricates a grant;
/// - no execution.
#[tokio::test]
async fn c15_flint_owned_aliases_teach_a_real_destination_without_acquisition() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let policy_requests = Arc::new(Mutex::new(Vec::new()));
    let resolver_requests = Arc::new(Mutex::new(Vec::new()));
    let runtime = runtime(
        RecordingPolicy {
            requests: policy_requests.clone(),
            decision: PolicyDecision::Allow,
        },
        RecordingResolver {
            requests: resolver_requests.clone(),
            resolution: CapabilityResolution::Unknown,
        },
        Arc::new(Mutex::new(Vec::new())),
    );

    // The HTTP destination must be a real builtin here, not just a string.
    assert!(
        flint_runtime::builtins::FOUNDATION_BUILTINS.contains(&"fetch"),
        "the remaining HTTP redirect destination must be a real builtin"
    );

    for (script, use_instead, runnable) in [
        // C53 owns curl/wget directly; http/httpie remain teaching redirects.
        ("http GET http://127.0.0.1:1/", "fetch", true),
        ("httpie GET http://127.0.0.1:1/", "fetch", true),
        // Shell-host wrappers: this runtime is already the shell.
        ("bash -lc 'echo ok'", "the command directly", false),
        ("sh -c 'echo ok'", "the command directly", false),
        ("zsh -lc 'echo ok'", "the command directly", false),
        ("dash -c 'echo ok'", "the command directly", false),
        ("cmd /c dir", "POSIX syntax directly", false),
        ("cmd.exe /c dir", "POSIX syntax directly", false),
    ] {
        let before = resolver_requests.lock().unwrap().len();
        let result = runtime
            .execute(request(script, workspace.path(), state.path()))
            .await
            .unwrap();

        assert_eq!(result.outcome, ExecutionOutcome::Failed, "{script}");
        let error = result.runtime_error.expect("a refusal must carry an error");
        assert_eq!(error.code, ErrorCode::UnsupportedConstruct, "{script}");
        let steer = error.steer.expect("an alias must teach");
        assert_eq!(steer.kind, "builtin_alias", "{script}");
        assert_eq!(
            steer.details.get("use").map(String::as_str),
            Some(use_instead),
            "{script}"
        );
        assert_eq!(steer.command.as_deref(), runnable.then_some(use_instead), "{script}");
        assert!(
            steer.details.contains_key("example"),
            "{script} must include a runnable example"
        );
        // A compatibility form resolves once (to learn there is no grant) and
        // never reaches authorization, so it cannot become a grant card.
        assert_eq!(resolver_requests.lock().unwrap().len(), before + 1, "{script}");
        assert!(result.stdout.retained.is_empty(), "{script} must not execute");
    }

    assert!(
        policy_requests.lock().unwrap().is_empty(),
        "a redirect must not reach the authorization boundary"
    );
}

/// Classification precedes acquisition for the alias family too: a redirect
/// arriving later in a pipeline, through xargs, or through an expanded command
/// position is still a redirect and still never a grant card.
#[tokio::test]
async fn c15_alias_classification_precedes_acquisition_in_every_position() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let policy_requests = Arc::new(Mutex::new(Vec::new()));
    let resolver_requests = Arc::new(Mutex::new(Vec::new()));
    let runtime = runtime(
        RecordingPolicy {
            requests: policy_requests.clone(),
            decision: PolicyDecision::Allow,
        },
        RecordingResolver {
            requests: resolver_requests.clone(),
            resolution: CapabilityResolution::Unknown,
        },
        Arc::new(Mutex::new(Vec::new())),
    );

    // Every command position Standalone actually implements. `xargs` is a
    // builtin here, so the alias is reached through it.
    //
    // `env` and `timeout` are deliberately absent: Code Dweller implements
    // them as builtins that unwrap to an inner command, while Standalone has
    // no `env`/`timeout` builtin at all, so they are ordinary unknown commands
    // in their own right. That is an architecture-only difference in which
    // wrappers exist — not a difference in how an alias is classified once
    // reached — and adding those builtins to force parity is out of C15 scope.
    for script in [
        "echo ok && httpie GET http://127.0.0.1:1/",
        "printf x | xargs httpie GET http://127.0.0.1:1/",
        "echo $(httpie GET http://127.0.0.1:1/)",
        "name=httpie; $name GET http://127.0.0.1:1/",
        "httpie GET http://127.0.0.1:1/ > out.txt",
    ] {
        let result = runtime
            .execute(request(script, workspace.path(), state.path()))
            .await
            .unwrap();
        assert_eq!(result.outcome, ExecutionOutcome::Failed, "{script}");
        let error = result.runtime_error.expect("a refusal must carry an error");
        assert_eq!(error.code, ErrorCode::UnsupportedConstruct, "{script}");
        let steer = error.steer.expect("an alias must teach");
        assert_eq!(steer.kind, "builtin_alias", "{script}");
        assert_eq!(
            steer.details.get("use").map(String::as_str),
            Some("fetch"),
            "{script}"
        );
    }

    assert!(
        policy_requests.lock().unwrap().is_empty(),
        "a redirect must not reach the authorization boundary"
    );
    assert!(
        !workspace.path().join("out.txt").exists(),
        "a redirect must not perform the redirection it was refused for"
    );
}

/// C15: the package-manager family is a PREFERENCE steer on Standalone too, and
/// it is bypassed by trusted evidence — but a GRANT ALONE does not bypass it.
///
/// A grant answers "may this run?", never "should the agent be choosing this
/// here?", so a durable global grant must not silently redefine preference.
/// Equally, a preference is never emitted toward a destination the host cannot
/// prove is reachable.
#[tokio::test]
async fn c15_preference_is_bypassed_by_evidence_and_gated_on_destination() {
    use flint_runtime::preference::{PackageTool, PreferenceContext};

    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let build = |granted: &[&str], preference: PreferenceContext| {
        build_runtime_with_preference(
            RecordingPolicy {
                requests: Arc::new(Mutex::new(Vec::new())),
                decision: PolicyDecision::Allow,
            },
            MultiGrantResolver {
                requests: requests.clone(),
                granted: granted.iter().map(|name| name.to_string()).collect(),
            },
            Arc::new(Mutex::new(Vec::new())),
            preference,
        )
    };

    // Bun granted => the destination is ACTIONABLE, so the canonical preference
    // applies and fabricates nothing.
    for (script, use_instead) in [
        ("npm install", "bun"),
        ("pnpm add left-pad", "bun"),
        ("yarn install", "bun"),
        ("npx vite", "bun x"),
        ("bunx cowsay hi", "bun x"),
    ] {
        let result = build(&["bun"], PreferenceContext::none())
            .execute(request(script, workspace.path(), state.path()))
            .await
            .unwrap();
        assert_eq!(result.outcome, ExecutionOutcome::Failed, "{script}");
        let error = result.runtime_error.expect("a steer must carry an error");
        assert_eq!(error.code, ErrorCode::PreferenceRedirect, "{script}");
        let steer = error.steer.expect("a preference must teach");
        assert_eq!(steer.kind, "preference", "{script}");
        assert_eq!(
            steer.details.get("use").map(String::as_str),
            Some(use_instead),
            "{script}"
        );
    }

    // The preference short-circuits BEFORE capability resolution, so none of the
    // above ever reached the resolver at all. That is the "never fabricate a
    // grant" proof: the destination was probed with a side-effect-free
    // `probe`, never a `resolve` that could emit a card.
    assert!(
        requests.lock().unwrap().is_empty(),
        "a preference steer must not reach capability resolution, and probing the \
         destination must never fabricate a capability request"
    );

    // npm granted, Bun NOT granted. A grant alone must not redefine preference,
    // and the preference must NOT be emitted toward an unproven destination — so
    // the granted npm runs.
    let result = build(&["npm"], PreferenceContext::none())
        .execute(request("npm --version", workspace.path(), state.path()))
        .await
        .unwrap();
    assert_eq!(
        result.outcome,
        ExecutionOutcome::Completed,
        "a granted npm with an unproven destination must run npm: {:?}",
        result.runtime_error
    );

    // Explicit user intent for npm bypasses the preference, so the grant is used.
    let result = build(&["npm"], PreferenceContext::for_tool(PackageTool::Npm))
        .execute(request(
            "npm external_process_probe_child --exact --nocapture",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    assert_eq!(
        result.outcome,
        ExecutionOutcome::Completed,
        "explicit user intent must reach the granted path: {:?}",
        result.runtime_error
    );
    assert!(
        String::from_utf8_lossy(&result.stdout.retained)
            .contains("FLINT_EXTERNAL_PROCESS_OK"),
        "the granted executable must really have run"
    );

    // User intent for npm does NOT cover a neighbour: `yarn` is ungranted and
    // unproven, so it is an honest unknown rather than a steer toward Bun.
    let result = build(&["npm"], PreferenceContext::for_tool(PackageTool::Npm))
        .execute(request("yarn install", workspace.path(), state.path()))
        .await
        .unwrap();
    let error = result.runtime_error.expect("yarn must be classified");
    assert_eq!(error.steer.unwrap().kind, "unknown_command");

    // KnownUnavailable is also positive actionable evidence: following the
    // preference can reach the real request_capability path, even though Bun is
    // not granted yet. The side-effect-free probe must not record a request.
    let known_requests = Arc::new(Mutex::new(Vec::new()));
    let known = build_runtime_with_preference(
        RecordingPolicy {
            requests: Arc::new(Mutex::new(Vec::new())),
            decision: PolicyDecision::Allow,
        },
        RecordingResolver {
            requests: known_requests.clone(),
            resolution: CapabilityResolution::KnownUnavailable(CapabilityRequest {
                execution_id: "probe".into(),
                command: "bun".into(),
            }),
        },
        Arc::new(Mutex::new(Vec::new())),
        PreferenceContext::none(),
    );
    let result = known
        .execute(request("npm install", workspace.path(), state.path()))
        .await
        .unwrap();
    let error = result.runtime_error.expect("preference");
    assert_eq!(error.code, ErrorCode::PreferenceRedirect);
    assert_eq!(error.steer.unwrap().kind, "preference");
    assert!(known_requests.lock().unwrap().is_empty());

    // A denied destination is not actionable and must not be advertised.
    let denied = build_runtime_with_preference(
        RecordingPolicy {
            requests: Arc::new(Mutex::new(Vec::new())),
            decision: PolicyDecision::Allow,
        },
        RecordingResolver {
            requests: Arc::new(Mutex::new(Vec::new())),
            resolution: CapabilityResolution::Denied {
                reason: "bun denied".into(),
            },
        },
        Arc::new(Mutex::new(Vec::new())),
        PreferenceContext::none(),
    );
    let result = denied
        .execute(request("npm install", workspace.path(), state.path()))
        .await
        .unwrap();
    assert_ne!(
        result.runtime_error.as_ref().and_then(|error| error.steer.as_ref()).map(|steer| steer.kind.as_str()),
        Some("preference")
    );

    // Deny-always on the ORIGINAL command is stronger than preference even
    // when the preferred destination itself is actionable.
    let original_denied = build_runtime_with_preference(
        RecordingPolicy {
            requests: Arc::new(Mutex::new(Vec::new())),
            decision: PolicyDecision::Allow,
        },
        ProbeMatrixResolver {
            requests: Arc::new(Mutex::new(Vec::new())),
            granted: BTreeSet::from(["bun".to_string()]),
            known_unavailable: BTreeSet::new(),
            denied: BTreeSet::from(["npm".to_string()]),
        },
        Arc::new(Mutex::new(Vec::new())),
        PreferenceContext::none(),
    );
    let result = original_denied
        .execute(request("npm install", workspace.path(), state.path()))
        .await
        .unwrap();
    let error = result.runtime_error.expect("deny-always");
    assert_eq!(error.code, ErrorCode::PolicyDenied);
    assert_ne!(error.steer.as_ref().map(|steer| steer.kind.as_str()), Some("preference"));
}

/// C15: an explicit capability grant outranks the UNCONDITIONAL alias redirect,
/// but a grant alone does NOT outrank a preference. Both halves are proved so
/// neither steer kind can be used to silently swallow a grant.
#[tokio::test]
async fn c15_a_grant_outranks_an_alias_but_not_a_preference() {
    use flint_runtime::preference::{PackageTool, PreferenceContext};

    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let build = |granted: &[&str], preference: PreferenceContext| {
        FlintRuntime::builder()
            .policy_engine(Arc::new(RecordingPolicy {
                requests: Arc::new(Mutex::new(Vec::new())),
                decision: PolicyDecision::Allow,
            }))
            .capability_resolver(Arc::new(MultiGrantResolver {
                requests: Arc::new(Mutex::new(Vec::new())),
                granted: granted.iter().map(|name| name.to_string()).collect(),
            }))
            .evidence_sink(Arc::new(RecordingEvidence(Arc::new(Mutex::new(Vec::new())))))
            .event_sink(Arc::new(NoopEvents))
            .mutation_sink(Arc::new(NoopMutations))
            .preference(preference)
            .build()
            .unwrap()
    };

    // Half one: no intent, npm granted AND bun granted. The preference still
    // wins, because a grant is not project intent — the steer is a preference,
    // not a denial of a capability the user explicitly approved.
    let result = build(&["npm", "bun"], PreferenceContext::none())
        .execute(request("npm install", workspace.path(), state.path()))
        .await
        .unwrap();
    assert_eq!(
        result.runtime_error.expect("preference").steer.unwrap().kind,
        "preference",
        "a grant alone must not redefine project preference"
    );

    // C53 promotes curl to a first-party builtin. A stale external grant
    // cannot bypass its credential policy.
    let result = build(&["curl"], PreferenceContext::none())
        .execute(request(
            "curl -u user:pass http://127.0.0.1:9/",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Denied);
    assert_eq!(result.runtime_error.unwrap().code, ErrorCode::PolicyDenied);

    // Half three: with explicit user intent for npm, the grant is honoured and
    // npm really runs.
    let runtime = build(&["npm"], PreferenceContext::for_tool(PackageTool::Npm));
    let result = runtime
        .execute(request(
            "npm external_process_probe_child --exact --nocapture",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    assert_eq!(
        result.outcome,
        ExecutionOutcome::Completed,
        "explicit user intent must reach the granted path: {:?}",
        result.runtime_error
    );
}

/// C15: the project-evidence boundary. A nested package is judged on its OWN
/// lockfile, and nothing above the authoritative workspace root is consulted.
#[tokio::test]
async fn c15_project_evidence_uses_effective_cwd_and_stops_at_the_workspace_root() {
    use flint_runtime::preference::{PackageTool, PreferenceContext};

    // A repo root that is a Bun project, with a nested pnpm package.
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    let nested = repo.join("packages").join("app");
    std::fs::create_dir_all(&nested).unwrap();
    std::fs::write(repo.join("bun.lock"), b"").unwrap();
    std::fs::write(nested.join("pnpm-lock.yaml"), b"").unwrap();
    let preferences = PreferenceContext::none().with_workspace_root(&repo);
    assert_eq!(
        preferences.project_tool(&nested),
        Some(PackageTool::Pnpm),
        "the nested package's own lockfile must win"
    );
    let inner = nested.join("src");
    std::fs::create_dir_all(&inner).unwrap();
    assert_eq!(
        preferences.project_tool(&inner),
        Some(PackageTool::Pnpm),
        "an inner cwd still resolves to the nested package"
    );

    // A lockfile ABOVE the workspace root is never visible.
    let workspace = temp.path().join("workspace");
    std::fs::create_dir_all(&workspace).unwrap();
    std::fs::write(temp.path().join("yarn.lock"), b"").unwrap();
    let preferences = PreferenceContext::none().with_workspace_root(&workspace);
    assert_eq!(
        preferences.project_tool(&workspace),
        None,
        "a lockfile above the workspace root must not be visible"
    );
    // And with no workspace root at all, no project evidence is consulted.
    assert_eq!(PreferenceContext::none().project_tool(&workspace), None);

    // An explicitly outside cwd is rejected before its lockfiles can affect
    // preference selection.
    let outside = temp.path().join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    std::fs::write(outside.join("yarn.lock"), b"").unwrap();
    assert_eq!(
        preferences.project_tool(&outside),
        None,
        "outside-workspace evidence must not be inspected as project intent"
    );
    let nonexistent_escape = workspace.join("..").join("outside").join("missing");
    assert_eq!(
        preferences.project_tool(&nonexistent_escape),
        None,
        "a nonexistent lexical escape must fail closed before reading its outside parent"
    );

    // package.json's packageManager declaration is strong evidence on the
    // Standalone side as well, matching Code Dweller.
    let declared = workspace.join("declared");
    std::fs::create_dir_all(&declared).unwrap();
    std::fs::write(
        declared.join("package.json"),
        br#"{"packageManager":"npm@10.9.0"}"#,
    )
    .unwrap();
    assert_eq!(preferences.project_tool(&declared), Some(PackageTool::Npm));
}

/// A redirect must not close the grant path. A genuine `KnownUnavailable`
/// capability still reaches approval, and an explicit grant still executes even
/// when the name is also an alias — the resolver's answer outranks the table.
#[tokio::test]
async fn c15_alias_family_preserves_the_grant_and_execution_paths() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let policy_requests = Arc::new(Mutex::new(Vec::new()));
    let resolver_requests = Arc::new(Mutex::new(Vec::new()));
    let runtime = runtime(
        RecordingPolicy {
            requests: policy_requests.clone(),
            decision: PolicyDecision::Allow,
        },
        RecordingResolver {
            requests: resolver_requests.clone(),
            // Real acquisition evidence: the resolver knows these tools exist.
            resolution: CapabilityResolution::KnownUnavailable(CapabilityRequest {
                execution_id: "c15".into(),
                command: "robocopy".into(),
            }),
        },
        Arc::new(Mutex::new(Vec::new())),
    );

    // Half one: a real known-but-not-granted capability still asks for a grant,
    // because a redirect must not swallow the approval path. (`sed` left this
    // list in C57: it is an owned builtin now, so an ungranted invocation is
    // an owned shell result rather than a capability denial — pinned below.)
    for script in ["robocopy src dst", "ripgrep needle ."] {
        let result = runtime
            .execute(request(script, workspace.path(), state.path()))
            .await
            .unwrap();
        assert_eq!(result.outcome, ExecutionOutcome::Denied, "{script}");
        let error = result.runtime_error.expect("a denial must carry an error");
        assert_eq!(error.code, ErrorCode::CapabilityRequired, "{script}");
        let steer = error.steer.expect("a grant request must teach");
        assert_eq!(steer.kind, "request_capability", "{script}");
    }

    // Half two: the same resolver, asked about an alias name, produces the
    // redirect — proving neither outcome fabricates the other.
    for script in ["httpie GET http://127.0.0.1:1/", "bash -lc 'echo ok'"] {
        let result = runtime
            .execute(request(script, workspace.path(), state.path()))
            .await
            .unwrap();
        assert_eq!(result.outcome, ExecutionOutcome::Failed, "{script}");
        let error = result.runtime_error.expect("a refusal must carry an error");
        assert_eq!(error.code, ErrorCode::UnsupportedConstruct, "{script}");
        assert_eq!(error.steer.unwrap().kind, "builtin_alias", "{script}");
    }

    assert!(policy_requests.lock().unwrap().is_empty());
    assert_eq!(resolver_requests.lock().unwrap().len(), 4);

    // C53 curl is a builtin even when an old external grant exists. The
    // first-party credential refusal must win before any executable launch.
    let granted_workspace = tempfile::tempdir().unwrap();
    let granted_state = tempfile::tempdir().unwrap();
    let executable = std::env::current_exe().unwrap();
    let registry = serde_json::json!({
        "schemaVersion": 1,
        "commands": {
            "curl": {
                "executable": executable,
                "sha256": file_sha256(&executable),
                "environment": { "FLINT_EXTERNAL_PROBE": "1" }
            }
        }
    });
    std::fs::write(
        granted_state.path().join("capabilities-v1.json"),
        serde_json::to_vec(&registry).unwrap(),
    )
    .unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: granted_workspace.path().into(),
        state_root: granted_state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();

    let result = host
        .runtime()
        .execute(request(
            "curl -u user:pass http://127.0.0.1:9/",
            granted_workspace.path(),
            granted_state.path(),
        ))
        .await
        .unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Denied, "{result:?}");
    assert_eq!(result.runtime_error.unwrap().code, ErrorCode::PolicyDenied);
    assert!(result.stdout.retained.is_empty());

    // C57: sed and awk are owned builtins too. An old external grant must not
    // externalize an owned head — the builtin wins and the grant stays unused
    // (the same precedence the C53 curl block pins for owned refusals).
    let sed_workspace = tempfile::tempdir().unwrap();
    let sed_state = tempfile::tempdir().unwrap();
    let sed_registry = serde_json::json!({
        "schemaVersion": 1,
        "commands": {
            "sed": {
                "executable": executable,
                "sha256": file_sha256(&executable),
                "environment": { "FLINT_EXTERNAL_PROBE": "1" }
            }
        }
    });
    std::fs::write(
        sed_state.path().join("capabilities-v1.json"),
        serde_json::to_vec(&sed_registry).unwrap(),
    )
    .unwrap();
    std::fs::write(
        sed_workspace.path().join("data.txt"),
        b"alpha 12\nbeta 7\ngamma 25\n",
    )
    .unwrap();
    let sed_host = LocalHost::open(LocalHostOptions {
        workspace_root: sed_workspace.path().into(),
        state_root: sed_state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();

    let sed_result = sed_host
        .runtime()
        .execute(request(
            "sed 's/a/@/g' data.txt",
            sed_workspace.path(),
            sed_state.path(),
        ))
        .await
        .unwrap();
    assert_eq!(sed_result.outcome, ExecutionOutcome::Completed, "{sed_result:?}");
    assert_eq!(
        String::from_utf8_lossy(&sed_result.stdout.retained),
        "@lph@ 12\nbet@ 7\ng@mm@ 25\n"
    );
}

/// K02 (G-02): the standalone `CapabilityRegistry` was removed as dead
/// architecture, so capability authority rests solely on the host resolver.
/// These tests pin the boundary that makes its absence safe: registry STATE is
/// grant evidence and nothing else. It cannot manufacture `KnownUnavailable`
/// when empty, and it cannot buy a recognized compatibility form when full.
#[tokio::test]
async fn k02_an_empty_capability_registry_never_manufactures_known_unavailable() {
    // A present-but-empty registry is the sharpest form of "no evidence". It
    // must produce the same honest unknown as an absent file, never
    // `KnownUnavailable` — which the runtime would report as
    // `capability_required` and steer toward acquiring, exactly the blanket
    // "registry miss means known-unavailable" inference C14 rejected.
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    std::fs::write(
        state.path().join("capabilities-v1.json"),
        br#"{"schemaVersion":1,"commands":{}}"#,
    )
    .unwrap();
    // CD's own K02 probe pins these outcomes under a CONTROLLED effective
    // PATH (StandaloneHost::with_effective_path, executor.rs:5420). ST mirrors
    // that control: without it the ambient PATH (which has npm/pip on this
    // machine) would turn these into CD's C56 g5 CapabilityRequired
    // PATH-evidence outcome instead of the honest unknown.
    let host = LocalHost::open_with_path_entries(
        LocalHostOptions {
            workspace_root: workspace.path().into(),
            state_root: state.path().into(),
            noninteractive: true,
        },
        Some(Vec::new()),
    )
    .await
    .unwrap();

    for script in [
        "frobnicate-3000",
        // Package managers are C15 preference rows; with `bun` and `python`
        // ungranted the destination is not actionable, so the preference is
        // withheld and each command is classified on its own evidence.
        "npm install",
        "npx vite",
        "pip install left-pad",
    ] {
        let result = host
            .runtime()
            .execute(request(script, workspace.path(), state.path()))
            .await
            .unwrap();
        assert_eq!(result.outcome, ExecutionOutcome::Denied, "{script}");
        let error = result.runtime_error.unwrap();
        assert_eq!(error.code, ErrorCode::CapabilityUnknown, "{script}");
        assert_eq!(error.steer.unwrap().kind, "unknown_command", "{script}");
    }
}

#[tokio::test]
async fn k02_an_explicit_grant_cannot_rescue_a_refused_compatibility_form() {
    // The inverse. A registry full of explicit, structurally valid grants still
    // cannot buy a recognized compatibility form, because C14 classifies before
    // it resolves: an explicit grant rescues only genuine external names. Every
    // grant below names a real runnable executable with a correct digest, so
    // these refusals cannot be explained by an unusable or absent grant.
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let executable = std::env::current_exe().unwrap();
    let commands: serde_json::Map<String, serde_json::Value> =
        ["move", "dir", "del", "Get-ChildItem", "exit", "source"]
            .into_iter()
            .map(|name| {
                (
                    name.to_string(),
                    serde_json::json!({
                        "executable": executable,
                        "sha256": file_sha256(&executable),
                        "environment": { "FLINT_EXTERNAL_PROBE": "1" }
                    }),
                )
            })
            .collect();
    std::fs::write(
        state.path().join("capabilities-v1.json"),
        serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 1,
            "commands": commands,
        }))
        .unwrap(),
    )
    .unwrap();
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();

    for (script, suggested_command) in [
        // C56: move/dir/del left this list -- they are owned builtins now
        // (CD executed reference, the_cave/convergence_reference/c56/), so a
        // grant is not even consulted; dispatch precedes resolution. The
        // grant-rescue pin survives for the still-refused compatibility
        // forms below.
        ("Get-ChildItem src", Some("ls")),
        // C30: `exit` left this list -- it is an owned builtin now, and the
        // executed reference gives it real termination semantics.
        ("source file", None),
    ] {
        let result = host
            .runtime()
            .execute(request(script, workspace.path(), state.path()))
            .await
            .unwrap();
        assert_eq!(result.outcome, ExecutionOutcome::Failed, "{script}");
        let error = result.runtime_error.unwrap();
        assert_eq!(error.code, ErrorCode::UnsupportedConstruct, "{script}");
        let steer = error.steer.unwrap();
        assert_eq!(steer.kind, "unsupported_construct", "{script}");
        assert_eq!(steer.command.as_deref(), suggested_command, "{script}");
        assert!(
            !String::from_utf8_lossy(&result.stdout.retained)
                .contains("FLINT_EXTERNAL_PROCESS_OK"),
            "{script} must refuse before acquisition rather than run the granted binary"
        );
    }
}

#[tokio::test]
async fn k02_preference_destination_gating_reads_only_the_live_registry() {
    // C15 steering is untouched by the removal. Destination actionability is
    // still decided by the side-effect-free `probe`, and `probe` still reads
    // only the host's grant map — the removed static registry was never part of
    // that path. Granting `bun` makes the preference fire; emptying that very
    // same registry withholds it, which is what proves the live resolver, and
    // not some other source of knowledge, is the only input.
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let executable = std::env::current_exe().unwrap();
    let capability_file = state.path().join("capabilities-v1.json");
    let entry = serde_json::json!({
        "executable": executable,
        "sha256": file_sha256(&executable),
        "environment": { "FLINT_EXTERNAL_PROBE": "1" }
    });

    std::fs::write(
        &capability_file,
        serde_json::to_vec(&serde_json::json!({
            "schemaVersion": 1,
            "commands": { "bun": entry },
        }))
        .unwrap(),
    )
    .unwrap();

    // `bun` is a real, granted destination, so the preference is honest.
    let host = LocalHost::open(LocalHostOptions {
        workspace_root: workspace.path().into(),
        state_root: state.path().into(),
        noninteractive: true,
    })
    .await
    .unwrap();
    let result = host
        .runtime()
        .execute(request("npm install", workspace.path(), state.path()))
        .await
        .unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Failed);
    let error = result.runtime_error.expect("a preference must carry an error");
    assert_eq!(error.code, ErrorCode::PreferenceRedirect);
    assert_eq!(error.steer.unwrap().kind, "preference");

    // The identical registry, emptied, withholds the preference: an
    // unreachable destination would only trade one dead end for another.
    // Controlled PATH as in the K02 probe (see the empty-registry test).
    std::fs::write(
        &capability_file,
        br#"{"schemaVersion":1,"commands":{}}"#,
    )
    .unwrap();
    let host = LocalHost::open_with_path_entries(
        LocalHostOptions {
            workspace_root: workspace.path().into(),
            state_root: state.path().into(),
            noninteractive: true,
        },
        Some(Vec::new()),
    )
    .await
    .unwrap();
    let result = host
        .runtime()
        .execute(request("npm install", workspace.path(), state.path()))
        .await
        .unwrap();
    assert_eq!(result.outcome, ExecutionOutcome::Denied);
    let error = result.runtime_error.unwrap();
    assert_eq!(error.code, ErrorCode::CapabilityUnknown);
    assert_eq!(error.steer.unwrap().kind, "unknown_command");
}
