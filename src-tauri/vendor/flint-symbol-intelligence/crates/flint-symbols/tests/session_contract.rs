use async_trait::async_trait;
use flint_core::{
    CanonicalProjectIdentity, FileEncoding, LineEnding, MutationKind, MutationPath,
    MutationSourceClass, WorkspaceMutationEventV2,
};
use flint_symbols::{
    decode_document, lsp_to_source_position, source_to_lsp_position, LanguageSessionState,
    ExpectedNotification, LanguageKey, LanguageSession, LanguageSessionConfig, OperationKind, PositionEncoding,
    RestartBudget, ServerCapability, SessionServices, SessionStateMachine, SessionTimeouts,
    SpawnedSymbolProcess, SymbolCancellation, SymbolError, SymbolErrorCode,
    SymbolEvidenceSink, SymbolEventSink, SymbolOperationEvidence, SymbolProcessControl,
    SymbolProcessSpec, SymbolProcessSupervisor, SymbolRuntimeEvent, SymbolWorkspaceReader,
    VersionedFile, SymbolSteerKind,
};
use flint_symbols::adapters::{
    adapter_for, AdapterInputs, ResolvedChildCapability, ResolvedComponent,
};
use lsp_types::Position;
use serde_json::{json, Value};
use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::DuplexStream;
use tokio::sync::{Mutex, oneshot};

#[test]
fn state_machine_accepts_only_normative_lifecycle_edges() {
    let mut state = SessionStateMachine::new();
    for next in [
        LanguageSessionState::Starting,
        LanguageSessionState::Initializing,
        LanguageSessionState::Indexing,
        LanguageSessionState::Ready,
        LanguageSessionState::Stopping,
        LanguageSessionState::Stopped,
    ] {
        state.transition(next).unwrap();
    }

    let error = state.transition(LanguageSessionState::Ready).unwrap_err();
    assert_eq!(error.code, SymbolErrorCode::ServerUnhealthy);

    let mut missing = SessionStateMachine::new();
    missing
        .transition(LanguageSessionState::ComponentMissing)
        .unwrap();
    missing.transition(LanguageSessionState::Installing).unwrap();
    missing.transition(LanguageSessionState::Starting).unwrap();
}

#[test]
fn restart_budget_allows_two_crashes_in_one_rolling_minute() {
    let mut budget = RestartBudget::default();
    assert_eq!(budget.record_crash(1_000), Some(Duration::from_secs(1)));
    assert_eq!(budget.record_crash(20_000), Some(Duration::from_secs(5)));
    assert_eq!(budget.record_crash(30_000), None);

    // The rolling window forgets old crashes.
    assert_eq!(budget.record_crash(62_000), Some(Duration::from_secs(5)));
    assert_eq!(budget.record_crash(91_000), Some(Duration::from_secs(5)));
    assert_eq!(budget.record_crash(92_000), None);
}

#[test]
fn versioned_bytes_preserve_encoding_line_endings_and_identity() {
    let file = VersionedFile::from_bytes(b"alpha\r\nbeta\r\n".to_vec(), Some("m1".into()));
    let decoded = decode_document(file).unwrap();
    assert_eq!(decoded.text, "alpha\r\nbeta\r\n");
    assert_eq!(decoded.identity.encoding, FileEncoding::Utf8);
    assert_eq!(decoded.identity.line_ending, LineEnding::Crlf);

    let bom = VersionedFile::from_bytes(
        [vec![0xef, 0xbb, 0xbf], "café".as_bytes().to_vec()].concat(),
        None,
    );
    assert_eq!(decode_document(bom).unwrap().identity.encoding, FileEncoding::Utf8Bom);

    let latin1 = VersionedFile::from_bytes(vec![b'c', b'a', b'f', 0xe9], None);
    let decoded = decode_document(latin1).unwrap();
    assert_eq!(decoded.text, "café");
    assert_eq!(decoded.identity.encoding, FileEncoding::Latin1);
}

#[test]
fn utf8_and_utf16_positions_convert_through_exact_text() {
    let text = "a🙂b\nsecond";
    let utf8 = lsp_to_source_position(text, Position::new(0, 5), PositionEncoding::Utf8).unwrap();
    let utf16 = lsp_to_source_position(text, Position::new(0, 3), PositionEncoding::Utf16).unwrap();
    assert_eq!(utf8, utf16);
    assert_eq!(utf8.line, 1);
    assert_eq!(utf8.column, 3);
    assert_eq!(
        source_to_lsp_position(text, utf8, PositionEncoding::Utf16).unwrap(),
        Position::new(0, 3)
    );

    let split_scalar = lsp_to_source_position(text, Position::new(0, 2), PositionEncoding::Utf16)
        .unwrap_err();
    assert_eq!(split_scalar.code, SymbolErrorCode::PositionInvalid);
}

fn adapter_inputs() -> AdapterInputs {
    let root = std::env::temp_dir().join("flint-managed-adapter-fixture");
    let target = "windows-x86_64".to_string();
    let mut components = BTreeMap::new();
    for (id, version, entrypoint) in [
        ("node-runtime", "v24.19.0", "node.exe"),
        ("typescript-language-server", "5.3.0", "package/lib/cli.mjs"),
        ("typescript", "5.9.3", "package/lib/tsserver.js"),
        ("pyright", "1.1.411", "package/langserver.index.js"),
        ("rust-analyzer", "2026-08-10.1", "rust-analyzer.exe"),
        ("gopls", "v0.23.0", "gopls.exe"),
    ] {
        let component_root = root.join(id);
        components.insert(
            id.to_string(),
            ResolvedComponent {
                component_id: id.into(),
                version: version.into(),
                target: target.clone(),
                root: component_root.clone(),
                entrypoint: component_root.join(entrypoint),
                entrypoint_sha256: "a".repeat(64),
            },
        );
    }
    let shim_root = root.join("shims");
    let child_capabilities = BTreeMap::from([
        (
            "cargo".into(),
            ResolvedChildCapability {
                capability_id: "cargo".into(),
                version: "1.97.1".into(),
                executable: shim_root.join("cargo.exe"),
                executable_sha256: "b".repeat(64),
            },
        ),
        (
            "rustc".into(),
            ResolvedChildCapability {
                capability_id: "rustc".into(),
                version: "1.97.1".into(),
                executable: shim_root.join("rustc.exe"),
                executable_sha256: "c".repeat(64),
            },
        ),
        (
            "go".into(),
            ResolvedChildCapability {
                capability_id: "go".into(),
                version: "1.26.5".into(),
                executable: shim_root.join("go.exe"),
                executable_sha256: "d".repeat(64),
            },
        ),
    ]);
    AdapterInputs {
        project_root: root.join("project"),
        target,
        components,
        child_capabilities,
        component_versions: BTreeMap::new(),
        catalog_version: "catalog-v1".into(),
        policy_fingerprint: "policy-v1".into(),
        settings_fingerprint: "settings-v1".into(),
    }
}

#[test]
fn custom_server_versions_propagate_to_the_same_checked_adapters() {
    let mut inputs = adapter_inputs();
    for (id, version) in [
        ("node-runtime", "v99.0.0"),
        ("typescript-language-server", "9.9.9"),
        ("typescript", "99.0.0"),
    ] {
        inputs.components.get_mut(id).unwrap().version = version.into();
        inputs.component_versions.insert(id.into(), version.into());
    }

    let profile = adapter_for(LanguageKey::TypeScript, &inputs).unwrap();
    assert_eq!(
        profile.components.iter().map(|item| (item.component_id.as_str(), item.version.as_str())).collect::<Vec<_>>(),
        vec![
            ("node-runtime", "v99.0.0"),
            ("typescript-language-server", "9.9.9"),
            ("typescript", "99.0.0"),
        ]
    );
    assert_eq!(profile.server.version, "9.9.9");
    assert_eq!(profile.expected_notifications[0].expected, json!("99.0.0"));
}

#[test]
fn external_rust_and_go_profiles_preserve_system_provenance_without_a_fake_version() {
    use flint_symbols::adapters::{adapter_for_external, ExternalServerExecutable};

    let mut inputs = adapter_inputs();
    inputs.components.clear();
    for (language, executable) in [
        (LanguageKey::Rust, "rust-analyzer.exe"),
        (LanguageKey::Go, "gopls.exe"),
    ] {
        let external = ExternalServerExecutable {
            executable: inputs.project_root.parent().unwrap().join("system").join(executable),
            executable_sha256: "e".repeat(64),
        };
        let profile = adapter_for_external(language, &inputs, &external).unwrap();
        assert!(profile.components.is_empty());
        assert_eq!(profile.process.executable, external.executable);
        assert_eq!(profile.server.version, "unknown");
        assert_eq!(profile.server.entrypoint_sha256, external.executable_sha256);
        assert_eq!(profile.catalog_version, format!("system-path-sha256:{}", external.executable_sha256));
        assert!(profile.gaps.iter().any(|gap| gap == "system_server_version_unverified"));
    }
    let unsupported = ExternalServerExecutable {
        executable: inputs.project_root.join("pyright.exe"),
        executable_sha256: "a".repeat(64),
    };
    assert!(adapter_for_external(LanguageKey::Python, &inputs, &unsupported).is_err());
}

#[test]
fn adapter_typescript_and_python_use_only_managed_node_and_scripts() {
    let inputs = adapter_inputs();
    let typescript = adapter_for(LanguageKey::TypeScript, &inputs).unwrap();
    assert_eq!(typescript.process.executable, inputs.components["node-runtime"].entrypoint);
    assert_eq!(typescript.process.args[1], "--stdio");
    assert_eq!(
        typescript.initialization_options["tsserver"]["path"],
        inputs.components["typescript"].entrypoint.to_string_lossy().as_ref()
    );
    assert_eq!(typescript.expected_notifications[0].method, "$/typescriptVersion");
    assert_eq!(typescript.expected_notifications[0].expected, json!("5.9.3"));
    assert!(typescript.expected_notifications[0].matches(
        "$/typescriptVersion",
        &json!({"version": "5.9.3", "source": "user-setting"})
    ));
    assert!(!typescript.expected_notifications[0].matches(
        "$/typescriptVersion",
        &json!({"version": "workspace"})
    ));

    let python = adapter_for(LanguageKey::Python, &inputs).unwrap();
    assert_eq!(python.process.executable, inputs.components["node-runtime"].entrypoint);
    assert_eq!(python.process.args[0], inputs.components["pyright"].entrypoint.to_string_lossy());
    assert!(python.gaps.iter().any(|gap| gap == "project_toolchain_missing"));
}

#[test]
fn adapter_rust_and_go_use_verified_direct_servers_and_controlled_child_path() {
    let inputs = adapter_inputs();
    let rust = adapter_for(LanguageKey::Rust, &inputs).unwrap();
    assert_eq!(rust.process.executable, inputs.components["rust-analyzer"].entrypoint);
    assert_eq!(rust.process.environment["PATH"], inputs.child_capabilities["cargo"].executable.parent().unwrap().to_string_lossy());
    assert_eq!(rust.initialization_options["cargo"]["buildScripts"]["enable"], false);
    assert_eq!(rust.initialization_options["procMacro"]["enable"], false);
    assert!(rust.gaps.iter().any(|gap| gap == "macro_expansion_unavailable"));

    let go = adapter_for(LanguageKey::Go, &inputs).unwrap();
    assert_eq!(go.process.executable, inputs.components["gopls"].entrypoint);
    assert_eq!(go.process.environment["GOTOOLCHAIN"], "local");
    assert_eq!(go.process.environment["GOOS"], "windows");
    assert_eq!(go.process.environment["GOARCH"], "amd64");
    assert_eq!(go.process.environment["PATH"], inputs.child_capabilities["go"].executable.parent().unwrap().to_string_lossy());
    assert!(go.gaps.iter().any(|gap| gap == "build_configuration_specific"));
}

#[test]
fn adapter_rejects_wrong_versions_targets_digests_and_relative_paths() {
    let mut inputs = adapter_inputs();
    inputs.components.get_mut("gopls").unwrap().version = "latest".into();
    assert_eq!(adapter_for(LanguageKey::Go, &inputs).unwrap_err().code, SymbolErrorCode::ComponentDrift);

    let mut inputs = adapter_inputs();
    inputs.components.get_mut("node-runtime").unwrap().entrypoint_sha256 = "BAD".into();
    assert_eq!(adapter_for(LanguageKey::TypeScript, &inputs).unwrap_err().code, SymbolErrorCode::ComponentDrift);

    let mut inputs = adapter_inputs();
    inputs.components.get_mut("pyright").unwrap().entrypoint = PathBuf::from("pyright.js");
    assert_eq!(adapter_for(LanguageKey::Python, &inputs).unwrap_err().code, SymbolErrorCode::ComponentDrift);
}

#[test]
fn adapter_ignores_plausible_project_and_global_executables() {
    let fixture = tempfile::tempdir().unwrap();
    let project = fixture.path().join("project");
    let project_bin = project.join("node_modules/.bin");
    std::fs::create_dir_all(&project_bin).unwrap();
    std::fs::write(project_bin.join("typescript-language-server.cmd"), b"ambient").unwrap();
    std::fs::write(project.join("gopls.exe"), b"ambient").unwrap();

    let mut inputs = adapter_inputs();
    inputs.project_root = project;
    let typescript = adapter_for(LanguageKey::TypeScript, &inputs).unwrap();
    let go = adapter_for(LanguageKey::Go, &inputs).unwrap();
    assert_eq!(typescript.process.executable, inputs.components["node-runtime"].entrypoint);
    assert_eq!(go.process.executable, inputs.components["gopls"].entrypoint);
    assert!(!typescript.process.executable.starts_with(&inputs.project_root));
    assert!(!go.process.executable.starts_with(&inputs.project_root));
}

#[derive(Default)]
struct RecordingHost {
    files: Mutex<BTreeMap<PathBuf, VersionedFile>>,
    events: Mutex<Vec<SymbolRuntimeEvent>>,
    evidence: Mutex<Vec<SymbolOperationEvidence>>,
    processes: Mutex<VecDeque<SpawnedSymbolProcess>>,
}

#[async_trait]
impl SymbolWorkspaceReader for RecordingHost {
    async fn read_versioned(&self, path: &Path) -> Result<VersionedFile, SymbolError> {
        self.files
            .lock()
            .await
            .get(path)
            .cloned()
            .ok_or_else(|| SymbolError::new(SymbolErrorCode::SourceUnreadable, "missing fixture file"))
    }
}

#[async_trait]
impl SymbolEventSink for RecordingHost {
    async fn emit(&self, event: SymbolRuntimeEvent) -> Result<(), SymbolError> {
        self.events.lock().await.push(event);
        Ok(())
    }
}

#[async_trait]
impl SymbolEvidenceSink for RecordingHost {
    async fn record(&self, evidence: SymbolOperationEvidence) -> Result<(), SymbolError> {
        self.evidence.lock().await.push(evidence);
        Ok(())
    }
}

#[async_trait]
impl SymbolProcessSupervisor for RecordingHost {
    async fn spawn_language_server(
        &self,
        _spec: &SymbolProcessSpec,
    ) -> Result<SpawnedSymbolProcess, SymbolError> {
        self.processes
            .lock()
            .await
            .pop_front()
            .ok_or_else(|| SymbolError::new(SymbolErrorCode::ServerStartFailed, "no fixture process"))
    }
}

struct CompletedControl;

#[async_trait]
impl SymbolProcessControl for CompletedControl {
    async fn wait(&self) -> Result<i32, SymbolError> {
        Ok(0)
    }

    async fn terminate(&self) -> Result<(), SymbolError> {
        Ok(())
    }
}

fn fixture_process() -> (SpawnedSymbolProcess, DuplexStream) {
    let (client, server) = tokio::io::duplex(64 * 1024);
    let (stdout, stdin) = tokio::io::split(client);
    let (stderr, stderr_writer) = tokio::io::duplex(64);
    drop(stderr_writer);
    (
        SpawnedSymbolProcess {
            stdin: Box::new(stdin),
            stdout: Box::new(stdout),
            stderr: Box::new(stderr),
            control: Arc::new(CompletedControl),
        },
        server,
    )
}

async fn read_message(reader: &mut flint_symbols::framing::FramedReader<tokio::io::ReadHalf<DuplexStream>>) -> Value {
    let frame = reader.read_frame().await.unwrap().unwrap();
    flint_symbols::framing::decode_message(&frame).unwrap()
}

#[tokio::test]
async fn initialized_session_is_degraded_honestly_and_synchronizes_open_documents() {
    let host = Arc::new(RecordingHost::default());
    host.files.lock().await.insert(
        PathBuf::from("src/main.rs"),
        VersionedFile::from_bytes("fn main() { println!(\"🙂\"); }\r\n".as_bytes().to_vec(), Some("v1".into())),
    );
    let (process, server_io) = fixture_process();
    host.processes.lock().await.push_back(process);
    let seen = Arc::new(Mutex::new(Vec::<String>::new()));
    let server_seen = Arc::clone(&seen);
    let server = tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(server_io);
        let mut reader = flint_symbols::framing::FramedReader::new(read);
        loop {
            let message = read_message(&mut reader).await;
            let method = message.get("method").and_then(Value::as_str).unwrap_or("");
            server_seen.lock().await.push(method.to_string());
            match method {
                "initialize" => {
                    assert_eq!(message["params"]["workspaceFolders"],
                        json!([{"uri": "file:///C:/fixture", "name": "fixture"}]));
                    assert_eq!(
                        message["params"]["capabilities"]["textDocument"]["documentSymbol"]
                            ["hierarchicalDocumentSymbolSupport"],
                        true
                    );
                    flint_symbols::framing::write_message(
                        &mut write,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": message["id"],
                            "result": {"capabilities": {
                                "documentSymbolProvider": true,
                                "referencesProvider": true,
                                "renameProvider": {"prepareProvider": true},
                                "positionEncoding": "utf-16"
                            }}
                        }),
                    )
                    .await
                    .unwrap();
                }
                "initialized" => {
                    flint_symbols::framing::write_message(
                        &mut write,
                        &json!({
                            "jsonrpc": "2.0",
                            "method": "$/typescriptVersion",
                            "params": {"version": "5.9.3", "source": "user-setting"}
                        }),
                    )
                    .await
                    .unwrap();
                }
                "fixture/ping" => {
                    flint_symbols::framing::write_message(
                        &mut write,
                        &json!({"jsonrpc": "2.0", "id": message["id"], "result": "pong"}),
                    )
                    .await
                    .unwrap();
                }
                "shutdown" => {
                    flint_symbols::framing::write_message(
                        &mut write,
                        &json!({"jsonrpc": "2.0", "id": message["id"], "result": null}),
                    )
                    .await
                    .unwrap();
                }
                "exit" => break,
                _ => {}
            }
        }
    });

    let project = CanonicalProjectIdentity {
        schema_version: 1,
        project_id: "project-fixture".into(),
        canonical_root: PathBuf::from("C:/fixture"),
    };
    let services = SessionServices {
        process: host.clone(),
        workspace: host.clone(),
        events: host.clone(),
        evidence: host.clone(),
    };
    let mut session = LanguageSession::start(
        LanguageSessionConfig {
            project: project.clone(),
            language: LanguageKey::TypeScript,
            process: SymbolProcessSpec {
                executable: PathBuf::from("C:/managed/fixture-lsp.exe"),
                args: Vec::new(),
                working_directory: PathBuf::from("C:/fixture"),
                environment: BTreeMap::new(),
            },
            initialization_options: json!({}),
            server_configuration: json!([]),
            workspace_folders: json!([{"uri": "file:///C:/fixture", "name": "fixture"}]),
            required_capabilities: vec![ServerCapability::DocumentSymbols],
            optional_capabilities: vec![ServerCapability::WorkspaceSymbols],
            expected_notifications: vec![ExpectedNotification {
                method: "$/typescriptVersion".into(),
                json_pointer: "/version".into(),
                expected: json!("5.9.3"),
                required: true,
            }],
            initial_gaps: Vec::new(),
            child_capabilities: Vec::new(),
            adapter_version: 1,
            server_identity: flint_symbols::ServerIdentity {
                component_id: "fixture-lsp".into(),
                version: "1.0.0".into(),
                entrypoint_sha256: "a".repeat(64),
            },
            catalog_version: "fixture-catalog".into(),
            policy_fingerprint: "fixture-policy".into(),
            settings_fingerprint: "fixture-settings".into(),
            operation_id: "start-1".into(),
        },
        services,
        SessionTimeouts::test_defaults(),
    )
    .await
    .unwrap();

    assert_eq!(session.state(), LanguageSessionState::Degraded);
    assert_eq!(session.position_encoding(), PositionEncoding::Utf16);
    session.open_document(Path::new("src/main.rs")).await.unwrap();
    assert_eq!(
        session
            .request_read(
                OperationKind::Custom,
                "fixture/ping",
                json!({}),
                SymbolCancellation::new(),
            )
            .await
            .unwrap(),
        json!("pong")
    );

    // Eight requests reach the server and exactly 64 more wait locally.
    let session = Arc::new(session);
    let mut cancellations = Vec::new();
    let mut requests = Vec::new();
    for _ in 0..72 {
        let cancellation = SymbolCancellation::new();
        cancellations.push(cancellation.clone());
        let session = Arc::clone(&session);
        requests.push(tokio::spawn(async move {
            session
                .request_read(OperationKind::Custom, "fixture/hold", json!({}), cancellation)
                .await
        }));
    }
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if session.request_load() == (8, 64) {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let overflow = session
        .request_read(
            OperationKind::Custom,
            "fixture/overflow",
            json!({}),
            SymbolCancellation::new(),
        )
        .await
        .unwrap_err();
    assert_eq!(overflow.code, SymbolErrorCode::ServerBusy);
    for cancellation in cancellations {
        cancellation.cancel();
    }
    for request in requests {
        assert_eq!(request.await.unwrap().unwrap_err().code, SymbolErrorCode::RequestCancelled);
    }
    assert_eq!(
        seen.lock().await.iter().filter(|method| method.as_str() == "fixture/hold").count(),
        8
    );
    let mut session = Arc::try_unwrap(session).ok().unwrap();

    host.files.lock().await.insert(
        PathBuf::from("src/main.rs"),
        VersionedFile::from_bytes(b"fn main() {}\r\n".to_vec(), Some("v2".into())),
    );
    session
        .synchronize(&WorkspaceMutationEventV2 {
            schema_version: 2,
            project: project.clone(),
            epoch: 2,
            operation_id: "mutation-1".into(),
            source_class: MutationSourceClass::External,
            paths: vec![MutationPath {
                path: PathBuf::from("src/main.rs"),
                kind: MutationKind::Modified,
                before: None,
                after: None,
                renamed_from: None,
            }],
            transaction_id: None,
            complete: true,
        })
        .await
        .unwrap();
    session
        .synchronize(&WorkspaceMutationEventV2 {
            schema_version: 2,
            project,
            epoch: 3,
            operation_id: "coverage-gap".into(),
            source_class: MutationSourceClass::Watcher,
            paths: vec![MutationPath {
                path: PathBuf::from("src/main.rs"),
                kind: MutationKind::CoverageLost,
                before: None,
                after: None,
                renamed_from: None,
            }],
            transaction_id: None,
            complete: false,
        })
        .await
        .unwrap();
    session.shutdown().await.unwrap();
    server.await.unwrap();

    let seen = seen.lock().await;
    assert!(seen.windows(2).any(|pair| pair == ["initialize", "initialized"]));
    assert!(seen.iter().any(|method| method == "textDocument/didOpen"));
    assert!(seen.iter().any(|method| method == "textDocument/didChange"));
    assert!(seen.iter().any(|method| method == "textDocument/didClose"));
    assert!(host
        .evidence
        .lock()
        .await
        .iter()
        .any(|entry| entry.outcome == "stopped"));
}

async fn delayed_workspace_readiness(language: LanguageKey, early_ready: bool) {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct CountTerminations(Arc<AtomicUsize>);
    #[async_trait]
    impl SymbolProcessControl for CountTerminations {
        async fn wait(&self) -> Result<i32, SymbolError> { Ok(0) }
        async fn terminate(&self) -> Result<(), SymbolError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }
    let host = Arc::new(RecordingHost::default());
    let inputs = adapter_inputs();
    let config = adapter_for(language, &inputs).unwrap().into_session_config(
        CanonicalProjectIdentity {
            schema_version: 1,
            project_id: "workspace-readiness".into(),
            canonical_root: inputs.project_root.clone(),
        },
        "workspace-readiness",
    );
    let (mut process, server_io) = fixture_process();
    let terminations = Arc::new(AtomicUsize::new(0));
    process.control = Arc::new(CountTerminations(terminations.clone()));
    host.processes.lock().await.push_back(process);
    let (release_tx, release_rx) = oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        let (read, mut write) = tokio::io::split(server_io);
        let mut reader = flint_symbols::framing::FramedReader::new(read);
        let initialize = read_message(&mut reader).await;
        assert_eq!(initialize["method"], "initialize");
        let ready = if language == LanguageKey::Rust {
            json!({"jsonrpc":"2.0","method":"experimental/serverStatus","params":{"health":"ok","quiescent":true}})
        } else {
            json!({"jsonrpc":"2.0","method":"window/logMessage","params":{"type":3,"message":"Found 2 source files"}})
        };
        // Before the initialize response is received, the old 32-entry
        // notification queue is already full. The readiness event must survive.
        for index in 0..96 {
            flint_symbols::framing::write_message(&mut write, &json!({
                "jsonrpc":"2.0","method":"$/progress","params":{"token":index,"value":{"kind":"report"}}
            })).await.unwrap();
        }
        if early_ready {
            flint_symbols::framing::write_message(&mut write, &ready).await.unwrap();
        }
        flint_symbols::framing::write_message(&mut write, &json!({
            "jsonrpc":"2.0","id":initialize["id"],"result":{"capabilities":{
                "documentSymbolProvider":true,"workspaceSymbolProvider":true,
                "referencesProvider":true,"renameProvider":{"prepareProvider":true}
            }}
        })).await.unwrap();
        assert_eq!(read_message(&mut reader).await["method"], "initialized");
        if !early_ready {
            // No semantic request may cross the wire until the readiness
            // barrier opens, even after a caller times out or cancels.
            tokio::select! {
                _ = release_rx => {}
                message = read_message(&mut reader) => panic!("premature semantic request: {message}"),
            }
            flint_symbols::framing::write_message(&mut write, &ready).await.unwrap();
        }
        let request = read_message(&mut reader).await;
        assert_eq!(request["method"], "textDocument/references");
        flint_symbols::framing::write_message(&mut write, &json!({
            "jsonrpc":"2.0","id":request["id"],"result":[{"uri":"file:///C:/fixture/main.rs"}]
        })).await.unwrap();
        let request = read_message(&mut reader).await;
        assert_eq!(request["method"], "shutdown");
        flint_symbols::framing::write_message(&mut write, &json!({
            "jsonrpc":"2.0","id":request["id"],"result":null
        })).await.unwrap();
        assert_eq!(read_message(&mut reader).await["method"], "exit");
    });
    let mut session = LanguageSession::start(config, SessionServices {
        process: host.clone(), workspace: host.clone(), events: host.clone(), evidence: host.clone(),
    }, SessionTimeouts {
        indexing_wait: Duration::from_millis(100),
        ..SessionTimeouts::test_defaults()
    }).await.unwrap();
    if early_ready {
        assert!(matches!(session.state(), LanguageSessionState::Ready | LanguageSessionState::Degraded));
    } else {
        assert_eq!(session.state(), LanguageSessionState::Indexing);
        assert_eq!(terminations.load(Ordering::SeqCst), 0);
        let error = session.request_read(OperationKind::References, "textDocument/references", json!({}), SymbolCancellation::new()).await.unwrap_err();
        assert_eq!(error.code, SymbolErrorCode::ServerBusy);
        assert_eq!(error.steer.unwrap().kind, SymbolSteerKind::RetrySymbolOperation);
        assert!(error.message.contains("96 progress notifications"));
        let cancellation = SymbolCancellation::new();
        let (result, _) = tokio::join!(
            session.request_read(OperationKind::References, "textDocument/references", json!({}), cancellation.clone()),
            async { tokio::task::yield_now().await; cancellation.cancel(); },
        );
        assert_eq!(result.unwrap_err().code, SymbolErrorCode::RequestCancelled);
        assert_eq!(terminations.load(Ordering::SeqCst), 0);
        release_tx.send(()).unwrap();
    }
    let result = session.request_read(OperationKind::References, "textDocument/references", json!({}), SymbolCancellation::new()).await.unwrap();
    assert_eq!(result.as_array().unwrap().len(), 1);
    session.refresh_readiness().await.unwrap();
    assert!(matches!(session.state(), LanguageSessionState::Ready | LanguageSessionState::Degraded));
    assert_eq!(session.generation(), 1);
    assert_eq!(terminations.load(Ordering::SeqCst), 0);
    assert_eq!(host.events.lock().await.iter().filter(|event| event.state == LanguageSessionState::Starting).count(), 1);
    session.shutdown().await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn rust_retains_indexing_session_after_timeout_and_cancellation() {
    delayed_workspace_readiness(LanguageKey::Rust, false).await;
}

#[tokio::test]
async fn pyright_retains_indexing_session_after_timeout_and_cancellation() {
    delayed_workspace_readiness(LanguageKey::Python, false).await;
}

#[tokio::test]
async fn rust_readiness_survives_notification_flood() {
    delayed_workspace_readiness(LanguageKey::Rust, true).await;
}

#[tokio::test]
async fn pyright_readiness_survives_notification_flood() {
    delayed_workspace_readiness(LanguageKey::Python, true).await;
}

#[tokio::test]
async fn typescript_references_wait_for_project_loading_to_finish() {
    let host = Arc::new(RecordingHost::default());
    host.files.lock().await.insert(
        PathBuf::from("src/main.ts"),
        VersionedFile::from_bytes(
            b"import { ping } from './shared';\nping();\n".to_vec(),
            Some("main-v1".into()),
        ),
    );
    host.files.lock().await.insert(
        PathBuf::from("src/shared.ts"),
        VersionedFile::from_bytes(
            b"export function ping() {}\n".to_vec(),
            Some("shared-v1".into()),
        ),
    );
    let inputs = adapter_inputs();
    let profile = adapter_for(LanguageKey::TypeScript, &inputs).unwrap();
    let project = CanonicalProjectIdentity {
        schema_version: 1,
        project_id: "typescript-readiness".into(),
        canonical_root: inputs.project_root.clone(),
    };
    let config = profile.into_session_config(project, "typescript-readiness");

    let (process, server_io) = fixture_process();
    host.processes.lock().await.push_back(process);
    let (read, write) = tokio::io::split(server_io);
    let writer = Arc::new(Mutex::new(write));
    let (load_started_tx, load_started_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    let (early_reference_tx, early_reference_rx) = oneshot::channel();
    let server = tokio::spawn(async move {
        let mut reader = flint_symbols::framing::FramedReader::new(read);
        let loaded = Arc::new(Mutex::new(false));
        let mut release_rx = Some(release_rx);
        let mut load_started_tx = Some(load_started_tx);
        let mut early_reference_tx = Some(early_reference_tx);
        loop {
            let message = read_message(&mut reader).await;
            match message.get("method").and_then(Value::as_str).unwrap_or("") {
                "initialize" => {
                    let mut write = writer.lock().await;
                    flint_symbols::framing::write_message(
                        &mut *write,
                        &json!({
                            "jsonrpc": "2.0",
                            "id": message["id"],
                            "result": {"capabilities": {
                                "documentSymbolProvider": true,
                                "referencesProvider": true,
                                "renameProvider": {"prepareProvider": true},
                                "positionEncoding": "utf-16"
                            }}
                        }),
                    )
                    .await
                    .unwrap();
                }
                "initialized" => {
                    let mut write = writer.lock().await;
                    for index in 0..96 {
                        flint_symbols::framing::write_message(&mut *write, &json!({
                            "jsonrpc":"2.0","method":"$/progress","params":{"token":index,"value":{"kind":"report"}}
                        })).await.unwrap();
                    }
                    flint_symbols::framing::write_message(
                        &mut *write,
                        &json!({
                            "jsonrpc": "2.0",
                            "method": "$/typescriptVersion",
                            "params": {"version": "5.9.3", "source": "user-setting"}
                        }),
                    )
                    .await
                    .unwrap();
                }
                "textDocument/didOpen" => {
                    {
                        let mut write = writer.lock().await;
                        flint_symbols::framing::write_message(
                            &mut *write,
                            &json!({
                                "jsonrpc": "2.0",
                                "method": "$/progress",
                                "params": {"token": "other-work", "value": {
                                    "kind": "begin",
                                    "title": "Compiling unrelated task"
                                }}
                            }),
                        )
                        .await
                        .unwrap();
                        flint_symbols::framing::write_message(
                            &mut *write,
                            &json!({
                                "jsonrpc": "2.0",
                                "method": "$/progress",
                                "params": {"token": "other-work", "value": {"kind": "end"}}
                            }),
                        )
                        .await
                        .unwrap();
                        flint_symbols::framing::write_message(
                            &mut *write,
                            &json!({
                                "jsonrpc": "2.0",
                                "method": "$/progress",
                                "params": {"token": "project-load", "value": {
                                    "kind": "begin",
                                    "title": "Initializing JS/TS language features…"
                                }}
                            }),
                        )
                        .await
                        .unwrap();
                    }
                    if let Some(send) = load_started_tx.take() {
                        let _ = send.send(());
                    }
                    if let Some(release) = release_rx.take() {
                        let writer = Arc::clone(&writer);
                        let loaded = Arc::clone(&loaded);
                        tokio::spawn(async move {
                            let _ = release.await;
                            *loaded.lock().await = true;
                            let mut write = writer.lock().await;
                            flint_symbols::framing::write_message(
                                &mut *write,
                                &json!({
                                    "jsonrpc": "2.0",
                                    "method": "$/progress",
                                    "params": {"token": "project-load", "value": {"kind": "end"}}
                                }),
                            )
                            .await
                            .unwrap();
                        });
                    }
                }
                "textDocument/references" => {
                    let ready = *loaded.lock().await;
                    if !ready {
                        if let Some(send) = early_reference_tx.take() {
                            let _ = send.send(());
                        }
                    }
                    let root = inputs.project_root.to_string_lossy().replace('\\', "/");
                    let result = if ready {
                        json!([
                            {"uri": format!("file:///{root}/src/shared.ts"), "range": {
                                "start": {"line": 0, "character": 16}, "end": {"line": 0, "character": 20}
                            }},
                            {"uri": format!("file:///{root}/src/main.ts"), "range": {
                                "start": {"line": 1, "character": 0}, "end": {"line": 1, "character": 4}
                            }}
                        ])
                    } else {
                        json!([])
                    };
                    let mut write = writer.lock().await;
                    flint_symbols::framing::write_message(
                        &mut *write,
                        &json!({"jsonrpc": "2.0", "id": message["id"], "result": result}),
                    )
                    .await
                    .unwrap();
                }
                "shutdown" => {
                    let mut write = writer.lock().await;
                    flint_symbols::framing::write_message(
                        &mut *write,
                        &json!({"jsonrpc": "2.0", "id": message["id"], "result": null}),
                    )
                    .await
                    .unwrap();
                }
                "exit" => break,
                _ => {}
            }
        }
    });

    let session = LanguageSession::start(
        config,
        SessionServices {
            process: host.clone(),
            workspace: host.clone(),
            events: host.clone(),
            evidence: host,
        },
        SessionTimeouts::test_defaults(),
    )
    .await
    .unwrap();
    let operation = tokio::spawn(async move {
        let mut session = session;
        let response = flint_symbols::SymbolToolEngine::new()
            .references(
                &mut session,
                flint_symbols::FindReferencesRequest {
                    queries: vec![flint_symbols::FindReferencesQuery {
                        target: flint_symbols::SymbolTarget::Position {
                            path: PathBuf::from("src/main.ts"),
                            line: 2,
                            column: 1,
                        },
                        include_declaration: true,
                        scope_path: None,
                        context_lines: 0,
                        limit: 100,
                        cursor: None,
                    }],
                },
                SymbolCancellation::new(),
            )
            .await;
        (session, response)
    });

    load_started_rx.await.unwrap();
    let early = tokio::time::timeout(Duration::from_millis(100), early_reference_rx).await;
    let _ = release_tx.send(());
    let (mut session, response) = tokio::time::timeout(Duration::from_secs(2), operation)
        .await
        .unwrap()
        .unwrap();
    session.shutdown().await.unwrap();
    server.await.unwrap();

    assert!(early.is_err(), "references must wait for TypeScript project loading");
    assert_eq!(response.status, flint_symbols::BatchStatus::Success);
    assert_eq!(response.results[0].items.len(), 2);
}
