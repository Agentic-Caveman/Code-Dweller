use async_trait::async_trait;
use flint_core::ErrorCode;
use flint_runtime::evidence::EvidenceEvent;
use flint_runtime::{
    AuthorizationRequest, CapabilityRequest, CapabilityResolution, CapabilityResolver,
    EventSink, EvidenceSink, ExecutionLimits, ExecutionOutcome, ExecutionRequest, FlintRuntime,
    HostError, PolicyDecision, PolicyEngine, RuntimeEvent, WorkspaceMutationEvent,
    WorkspaceMutationSink,
};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

/// Create a Windows directory junction for a fixture.
///
/// `cmd` is resolved through COMSPEC rather than PATH: under the test
/// containment token `cmd` is not on PATH. `/d` disables cmd's Command
/// Processor AutoRun, which here defines `doskey`; doskey is unavailable, and
/// without `/d` cmd exits nonzero even when mklink succeeded. The junction is
/// then verified on disk rather than trusted from an exit status.
#[cfg(windows)]
fn create_test_junction(link: impl AsRef<str>, target: impl AsRef<str>) {
    let (link, target) = (link.as_ref(), target.as_ref());
    let comspec =
        std::env::var("COMSPEC").unwrap_or_else(|_| r"C:\Windows\System32\cmd.exe".to_string());
    let output = std::process::Command::new(comspec)
        .args(["/d", "/c", "mklink", "/J", link, target])
        .output()
        .unwrap_or_else(|error| panic!("could not launch cmd to create a test junction: {error}"));
    assert!(
        output.status.success(),
        "could not create test junction {link} -> {target}\nstdout: {}\nstderr: {}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    // Verify the fixture itself: a directory junction exists, is a directory,
    // and resolves through to its target.
    let link_path = std::path::Path::new(link);
    assert!(
        link_path.is_dir(),
        "test junction {link} was not created as a directory"
    );
    assert!(
        link_path.join(".").is_dir(),
        "test junction {link} does not resolve through to {target}"
    );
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

struct DenyBasenamePolicy {
    denied: String,
    requests: Arc<Mutex<Vec<AuthorizationRequest>>>,
}

#[async_trait]
impl PolicyEngine for DenyBasenamePolicy {
    async fn evaluate(&self, request: AuthorizationRequest) -> Result<PolicyDecision, HostError> {
        let denied = matches!(
            &request,
            AuthorizationRequest::FileRead { path, .. }
                | AuthorizationRequest::FileWrite { path, .. }
                | AuthorizationRequest::FileDelete { path, .. }
                if path.file_name().and_then(|name| name.to_str()) == Some(self.denied.as_str())
        );
        self.requests.lock().unwrap().push(request);
        if denied {
            Ok(PolicyDecision::Deny {
                code: ErrorCode::PolicyDenied,
                reason: format!("read denied for {}", self.denied),
                steer: None,
            })
        } else {
            Ok(PolicyDecision::Allow)
        }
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

fn runtime(
    denied: &str,
    requests: Arc<Mutex<Vec<AuthorizationRequest>>>,
) -> FlintRuntime {
    runtime_with_policy(Arc::new(DenyBasenamePolicy {
        denied: denied.into(),
        requests,
    }))
}

fn runtime_with_policy(policy: Arc<dyn PolicyEngine>) -> FlintRuntime {
    FlintRuntime::builder()
        .policy_engine(policy)
        .capability_resolver(Arc::new(NoCapabilities))
        .evidence_sink(Arc::new(NoEvidence))
        .event_sink(Arc::new(NoEvents))
        .mutation_sink(Arc::new(NoMutations))
        .build()
        .unwrap()
}

struct MutateOnReadPolicy {
    trigger: String,
    target: PathBuf,
    replacement: &'static [u8],
    requests: Arc<Mutex<Vec<AuthorizationRequest>>>,
    mutated: AtomicBool,
}

#[async_trait]
impl PolicyEngine for MutateOnReadPolicy {
    async fn evaluate(&self, request: AuthorizationRequest) -> Result<PolicyDecision, HostError> {
        let should_mutate = matches!(
            &request,
            AuthorizationRequest::FileRead { path, .. }
                if path.file_name().and_then(|name| name.to_str()) == Some(self.trigger.as_str())
        );
        self.requests.lock().unwrap().push(request);
        if should_mutate && !self.mutated.swap(true, Ordering::Relaxed) {
            std::fs::write(&self.target, self.replacement).map_err(|error| HostError {
                code: "test_mutation_failed".into(),
                message: error.to_string(),
            })?;
        }
        Ok(PolicyDecision::Allow)
    }
}

fn file_read_paths(requests: &[AuthorizationRequest]) -> Vec<PathBuf> {
    requests
        .iter()
        .filter_map(|request| match request {
            AuthorizationRequest::FileRead { path, .. } => Some(path.clone()),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn ls_double_dash_target_is_authorized_before_execution() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("-secret"), b"secret").unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));

    let result = runtime("-secret", requests.clone())
        .execute(request("ls -- -secret", workspace.path(), state.path()))
        .await
        .unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Denied);
    assert_eq!(
        result.runtime_error.as_ref().map(|error| &error.code),
        Some(&ErrorCode::PolicyDenied)
    );
    assert!(result.stdout.retained.is_empty());
    assert!(
        file_read_paths(&requests.lock().unwrap())
            .iter()
            .any(|path| path.file_name().and_then(|name| name.to_str()) == Some("-secret")),
        "the target after -- must be present in the authorization set"
    );
}

#[tokio::test]
async fn head_authorizes_the_same_operand_that_execution_reads() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("denied.txt"), b"secret\n").unwrap();
    std::fs::write(workspace.path().join("allowed.txt"), b"allowed\n").unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));

    let result = runtime("denied.txt", requests.clone())
        .execute(request(
            "head denied.txt allowed.txt",
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Denied);
    assert_eq!(
        result.runtime_error.as_ref().map(|error| &error.code),
        Some(&ErrorCode::PolicyDenied)
    );
    assert!(result.stdout.retained.is_empty());
    assert!(
        file_read_paths(&requests.lock().unwrap())
            .iter()
            .any(|path| path.file_name().and_then(|name| name.to_str()) == Some("denied.txt")),
        "the first operand read by head must be authorized"
    );
}

#[tokio::test]
async fn wc_and_sort_authorize_the_same_first_operand_that_execution_reads() {
    for command in ["wc denied.txt allowed.txt", "sort denied.txt allowed.txt"] {
        let workspace = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        std::fs::write(workspace.path().join("denied.txt"), b"secret\n").unwrap();
        std::fs::write(workspace.path().join("allowed.txt"), b"allowed\n").unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));

        let result = runtime("denied.txt", requests.clone())
            .execute(request(command, workspace.path(), state.path()))
            .await
            .unwrap();

        assert_eq!(result.outcome, ExecutionOutcome::Denied, "command: {command}");
        assert_eq!(
            result.runtime_error.as_ref().map(|error| &error.code),
            Some(&ErrorCode::PolicyDenied),
            "command: {command}"
        );
        assert!(result.stdout.retained.is_empty(), "command: {command}");
        assert!(
            file_read_paths(&requests.lock().unwrap())
                .iter()
                .any(|path| path.file_name().and_then(|name| name.to_str()) == Some("denied.txt")),
            "the first operand must be authorized for {command}"
        );
    }
}

#[tokio::test]
async fn fetch_authorizes_the_output_target_that_execution_writes() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let mut request = [0; 512];
        let _ = stream.read(&mut request).await.unwrap();
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\n\r\nFlint")
            .await
            .unwrap();
    });
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));

    let result = runtime("denied.txt", requests.clone())
        .execute(request(
            &format!(
                "fetch http://{address}/body -o allowed.txt -o denied.txt"
            ),
            workspace.path(),
            state.path(),
        ))
        .await
        .unwrap();
    server.abort();
    let _ = server.await;

    assert_eq!(result.outcome, ExecutionOutcome::Denied);
    assert_eq!(
        result.runtime_error.as_ref().map(|error| &error.code),
        Some(&ErrorCode::PolicyDenied)
    );
    assert!(!workspace.path().join("denied.txt").exists());
    assert!(
        requests.lock().unwrap().iter().any(|request| matches!(
            request,
            AuthorizationRequest::FileWrite { path, .. }
                if path.file_name().and_then(|name| name.to_str()) == Some("denied.txt")
        )),
        "the final fetch output target must be authorized"
    );
}

#[tokio::test]
async fn archive_creation_authorizes_descendants_before_reading_them() {
    for command in ["zip bundle.zip sources", "tar -cf bundle.tar sources"] {
        let workspace = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let sources = workspace.path().join("sources");
        std::fs::create_dir(&sources).unwrap();
        std::fs::write(sources.join("denied.txt"), b"secret").unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));

        let result = runtime("denied.txt", requests.clone())
            .execute(request(command, workspace.path(), state.path()))
            .await
            .unwrap();

        assert_eq!(result.outcome, ExecutionOutcome::Denied, "command: {command}");
        assert_eq!(
            result.runtime_error.as_ref().map(|error| &error.code),
            Some(&ErrorCode::PolicyDenied),
            "command: {command}"
        );
        assert!(
            !workspace.path().join(if command.starts_with("zip") { "bundle.zip" } else { "bundle.tar" }).exists(),
            "command: {command}"
        );
        assert!(
            requests.lock().unwrap().iter().any(|request| matches!(
                request,
                AuthorizationRequest::FileRead { path, .. }
                    if path.file_name().and_then(|name| name.to_str()) == Some("denied.txt")
            )),
            "the archive descendant must be authorized before it is read: {command}"
        );
    }
}

#[tokio::test]
async fn c50_archive_listing_authorizes_reads_without_destination_writes() {
    for (create, list, archive) in [
        (
            "zip bundle.zip source.txt",
            "unzip -lq bundle.zip -d c50-list-destination",
            "bundle.zip",
        ),
        (
            "tar -cf bundle.tar source.txt",
            "tar -tvf bundle.tar",
            "bundle.tar",
        ),
        (
            "zip bundle.zip source.txt",
            "unzip -vq bundle.zip -d c50-list-destination",
            "bundle.zip",
        ),
    ] {
        let workspace = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        std::fs::write(workspace.path().join("source.txt"), b"payload").unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));

        let created = runtime("c50-list-destination", requests.clone())
            .execute(request(create, workspace.path(), state.path()))
            .await
            .unwrap();
        assert_eq!(created.outcome, ExecutionOutcome::Completed, "{create}: {created:?}");
        requests.lock().unwrap().clear();

        let listed = runtime("c50-list-destination", requests.clone())
            .execute(request(list, workspace.path(), state.path()))
            .await
            .unwrap();
        assert_eq!(listed.outcome, ExecutionOutcome::Completed, "{list}: {listed:?}");
        let requests = requests.lock().unwrap();
        assert!(requests.iter().any(|request| matches!(
            request,
            AuthorizationRequest::FileRead { path, .. }
                if path.file_name().and_then(|name| name.to_str()) == Some(archive)
        )), "listing must authorize its archive read: {list}");
        assert!(!requests.iter().any(|request| matches!(
            request,
            AuthorizationRequest::FileWrite { .. }
        )), "listing must not ask for any destination write authority: {list}");
        assert!(!workspace.path().join("c50-list-destination").exists());
    }
}

#[tokio::test]
async fn archive_creation_preserves_nested_members_for_zip_and_tar() {
    let workspace = tempfile::tempdir().unwrap();
    let sources = workspace.path().join("sources/nested/deeper");
    std::fs::create_dir_all(&sources).unwrap();
    std::fs::write(sources.join("allowed.txt"), b"nested payload").unwrap();

    for (create, extract, member) in [
        (
            "zip bundle.zip sources",
            "unzip bundle.zip -d zip-output",
            "zip-output/sources/nested/deeper/allowed.txt",
        ),
        (
            "tar -cf bundle.tar sources",
            "tar -xf bundle.tar -C tar-output",
            "tar-output/sources/nested/deeper/allowed.txt",
        ),
    ] {
        let state = tempfile::tempdir().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let result = runtime("never-denied.txt", requests.clone())
            .execute(request(create, workspace.path(), state.path()))
            .await
            .unwrap();
        assert_eq!(result.outcome, ExecutionOutcome::Completed, "command: {create}");

        let result = runtime("never-denied.txt", requests)
            .execute(request(extract, workspace.path(), state.path()))
            .await
            .unwrap();
        assert_eq!(result.outcome, ExecutionOutcome::Completed, "command: {extract}");
        assert_eq!(
            std::fs::read(workspace.path().join(member)).unwrap(),
            b"nested payload",
            "archive member: {member}"
        );
    }
}

// C49: archive creation aligns to the pinned P05 profile -- deterministic
// bytes, entry order, modes, timestamps, and record size, with unsafe member
// operands refused (the C49 CD -> ST lane).
#[tokio::test]
async fn archive_creation_matches_p05_layout_metadata_and_bytes() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let tree = workspace.path().join("tree");
    std::fs::create_dir_all(tree.join("nested")).unwrap();
    std::fs::create_dir(tree.join("empty")).unwrap();
    std::fs::write(tree.join("alpha.txt"), b"alpha\n").unwrap();
    std::fs::write(tree.join("nested/beta.bin"), [0x42, 0x00, 0xff, 0x0a]).unwrap();
    std::fs::write(tree.join("nested/gamma.txt"), b"gamma\n").unwrap();

    for path in [
        tree.join("alpha.txt"),
        tree.join("nested/beta.bin"),
        tree.join("nested/gamma.txt"),
    ] {
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new()
                    .set_modified(UNIX_EPOCH + Duration::from_secs(981_173_106)),
            )
            .unwrap();
    }

    let commands = |stamp: &str| {
        format!(
            "zip tree-{stamp}.zip tree; tar -cf tree-{stamp}.tar tree; tar -czf tree-{stamp}.tgz tree; \
             zip empty-{stamp}.zip tree/empty; tar -cf empty-{stamp}.tar tree/empty; tar -czf empty-{stamp}.tgz tree/empty; \
             zip multiple-{stamp}.zip tree/nested/gamma.txt tree/alpha.txt; \
             tar -cf multiple-{stamp}.tar tree/nested/gamma.txt tree/alpha.txt; \
             tar -czf multiple-{stamp}.tgz tree/nested/gamma.txt tree/alpha.txt"
        )
    };
    let result = runtime("never-denied.txt", Arc::new(Mutex::new(Vec::new())))
        .execute(request(&commands("a"), workspace.path(), state.path()))
        .await
        .unwrap();
    assert_eq!(
        result.outcome,
        ExecutionOutcome::Completed,
        "{:?}",
        result.runtime_error
    );

    // Code Dweller's P05 hashes pin the shared Flint serialization profile.
    let expected_hashes = [
        (
            "tree-a.zip",
            "222009bf0351f9faf955ff2c499fb01ffdbaffb53d5db7c25bb1c2170b4613aa",
        ),
        (
            "empty-a.zip",
            "9732a07d0063593ed482f3492fa1cc42b50819f6dd99ec46a6f49c2bca2aa1c4",
        ),
        (
            "multiple-a.zip",
            "abcc35ec51bf7174b992402563811165c085e45dd4420b7cf13440f2e4628214",
        ),
        (
            "tree-a.tar",
            "92b93914e465ea2b1619f7cd6141eb8bf6546a1e59203af9eb9d65ea12772a64",
        ),
        (
            "empty-a.tar",
            "65c8955d74f5025bd8b4a50d9f150ab9db49c2f92d28aff11cefc24e1f36cd44",
        ),
        (
            "multiple-a.tar",
            "b3e57cd75cddec92654bbb4d21d691d165fdb36f042ce1eec57a78760bd21250",
        ),
        (
            "tree-a.tgz",
            "ae8eb26523d444e3ca06b219c70dadcefa47d0888521ea6e9b23f5b78e21cb84",
        ),
        (
            "empty-a.tgz",
            "fba05767b47a93c55eba9d87a0e17b7f1d12c5c996b8e59d40fe74029c78ef05",
        ),
        (
            "multiple-a.tgz",
            "f2c54c6ee4c59ad1d27f35ea58f696a9b61c1ea0d52d2a5b6aaaf010031caf97",
        ),
    ];
    for (name, expected) in expected_hashes {
        let bytes = std::fs::read(workspace.path().join(name)).unwrap();
        assert_eq!(format!("{:x}", Sha256::digest(&bytes)), expected, "{name}");
    }

    let expected_tree = [
        "tree/",
        "tree/alpha.txt",
        "tree/empty/",
        "tree/nested/",
        "tree/nested/beta.bin",
        "tree/nested/gamma.txt",
    ];
    let zip_bytes = std::fs::read(workspace.path().join("tree-a.zip")).unwrap();
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(&zip_bytes)).unwrap();
    let zip_names = (0..zip.len())
        .map(|index| zip.by_index(index).unwrap().name().to_owned())
        .collect::<Vec<_>>();
    assert_eq!(zip_names, expected_tree);
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(&zip_bytes)).unwrap();
    for index in 0..zip.len() {
        let entry = zip.by_index(index).unwrap();
        let (mode, compression) = if entry.is_dir() {
            (0o40755, zip::CompressionMethod::Stored)
        } else {
            (0o100644, zip::CompressionMethod::Deflated)
        };
        assert_eq!(entry.unix_mode(), Some(mode), "{}", entry.name());
        assert_eq!(
            entry.last_modified(),
            Some(zip::DateTime::default()),
            "{}",
            entry.name()
        );
        assert_eq!(entry.compression(), compression, "{}", entry.name());
    }

    let tar_bytes = std::fs::read(workspace.path().join("tree-a.tar")).unwrap();
    assert_eq!(tar_entry_names(&tar_bytes), expected_tree);
    assert_tar_metadata_and_padding(&tar_bytes);
    assert_eq!(
        zip_entry_names(&std::fs::read(workspace.path().join("empty-a.zip")).unwrap()),
        ["tree/empty/"]
    );
    assert_eq!(
        tar_entry_names(&std::fs::read(workspace.path().join("empty-a.tar")).unwrap()),
        ["tree/empty/"]
    );
    let expected_multiple = ["tree/nested/gamma.txt", "tree/alpha.txt"];
    assert_eq!(
        zip_entry_names(&std::fs::read(workspace.path().join("multiple-a.zip")).unwrap()),
        expected_multiple
    );
    assert_eq!(
        tar_entry_names(&std::fs::read(workspace.path().join("multiple-a.tar")).unwrap()),
        expected_multiple
    );

    let gzip_bytes = std::fs::read(workspace.path().join("tree-a.tgz")).unwrap();
    assert_eq!(
        &gzip_bytes[..10],
        &[0x1f, 0x8b, 0x08, 0, 0, 0, 0, 0, 0, 0xff]
    );
    let mut decoder = flate2::read::GzDecoder::new(std::io::Cursor::new(gzip_bytes));
    let mut decompressed = Vec::new();
    decoder.read_to_end(&mut decompressed).unwrap();
    assert_eq!(decompressed, tar_bytes);

    for path in [
        tree.join("alpha.txt"),
        tree.join("nested/beta.bin"),
        tree.join("nested/gamma.txt"),
    ] {
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new()
                    .set_modified(UNIX_EPOCH + Duration::from_secs(1_720_429_811)),
            )
            .unwrap();
    }
    let result = runtime("never-denied.txt", Arc::new(Mutex::new(Vec::new())))
        .execute(request(&commands("b"), workspace.path(), state.path()))
        .await
        .unwrap();
    assert_eq!(
        result.outcome,
        ExecutionOutcome::Completed,
        "{:?}",
        result.runtime_error
    );
    for (name, _) in expected_hashes {
        let changed_name = name.replace("-a.", "-b.");
        assert_eq!(
            std::fs::read(workspace.path().join(name)).unwrap(),
            std::fs::read(workspace.path().join(changed_name)).unwrap(),
            "archive bytes must not change with source timestamps: {name}"
        );
    }
}

#[tokio::test]
async fn archive_creation_never_emits_unsafe_source_names() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    std::fs::create_dir(workspace.path().join("sub")).unwrap();
    std::fs::write(workspace.path().join("sub/absolute.txt"), b"absolute").unwrap();
    std::fs::write(workspace.path().join("file.txt"), b"parent").unwrap();
    let absolute = workspace
        .path()
        .join("sub/absolute.txt")
        .to_string_lossy()
        .replace('\\', "/");

    let cases = [
        (format!("zip absolute.zip '{absolute}'"), "absolute.zip", true),
        (
            format!("tar -cf absolute.tar '{absolute}'"),
            "absolute.tar",
            false,
        ),
        ("zip parent.zip sub/../file.txt".into(), "parent.zip", true),
        (
            "tar -cf parent.tar sub/../file.txt".into(),
            "parent.tar",
            false,
        ),
    ];
    let mut unsafe_entries = Vec::new();
    for (command, name, is_zip) in cases {
        let result = runtime("never-denied.txt", Arc::new(Mutex::new(Vec::new())))
            .execute(request(&command, workspace.path(), state.path()))
            .await
            .unwrap();
        let archive_path = workspace.path().join(name);
        if result.outcome == ExecutionOutcome::Completed && result.shell_exit_code == Some(0) {
            let bytes = std::fs::read(&archive_path).unwrap();
            let entries = if is_zip {
                zip_entry_names(&bytes)
            } else {
                tar_entry_names(&bytes)
            };
            assert_eq!(entries.len(), 1, "{command}");
            for entry in entries {
                let normalized = entry.replace('\\', "/");
                if normalized.starts_with('/')
                    || normalized.contains(':')
                    || normalized.split('/').any(|part| matches!(part, "." | ".."))
                {
                    unsafe_entries.push(format!("{command}: {entry}"));
                }
            }
        } else {
            assert!(
                !archive_path.exists(),
                "a refused archive creation must not publish {name}: {:?}",
                result.runtime_error
            );
            assert!(
                result
                    .runtime_error
                    .as_ref()
                    .is_some_and(|error| error.message.contains("unsafe archive entry")),
                "archive refusal should explain the unsafe name: {:?}",
                result.runtime_error
            );
        }
    }
    assert!(unsafe_entries.is_empty(), "unsafe archive entries: {unsafe_entries:?}");
}

fn zip_entry_names(bytes: &[u8]) -> Vec<String> {
    let mut archive = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
    (0..archive.len())
        .map(|index| archive.by_index(index).unwrap().name().to_owned())
        .collect()
}

fn tar_entry_names(bytes: &[u8]) -> Vec<String> {
    tar::Archive::new(std::io::Cursor::new(bytes))
        .entries()
        .unwrap()
        .map(|entry| String::from_utf8(entry.unwrap().path_bytes().into_owned()).unwrap())
        .collect()
}

fn assert_tar_metadata_and_padding(bytes: &[u8]) {
    assert_eq!(bytes.len() % 10_240, 0);
    assert!(bytes[bytes.len() - 1_024..].iter().all(|byte| *byte == 0));
    for entry in tar::Archive::new(std::io::Cursor::new(bytes))
        .entries()
        .unwrap()
    {
        let entry = entry.unwrap();
        let header = entry.header();
        assert!(header.as_bytes()[108..124].iter().all(|byte| *byte == 0));
        assert_eq!(header.mtime().unwrap(), 0);
        assert_eq!(
            header.mode().unwrap(),
            if header.entry_type().is_dir() {
                0o755
            } else {
                0o644
            }
        );
    }
}

#[tokio::test]
async fn archive_creation_rejects_entries_inserted_after_authorization() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let sources = workspace.path().join("sources");
    std::fs::create_dir(&sources).unwrap();
    let inserted = sources.join("inserted.txt");
    std::fs::write(sources.join("allowed.txt"), b"allowed").unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let policy = Arc::new(MutateOnReadPolicy {
        trigger: "allowed.txt".into(),
        target: inserted.clone(),
        replacement: b"inserted after authorization",
        requests: requests.clone(),
        mutated: AtomicBool::new(false),
    });

    let result = runtime_with_policy(policy)
        .execute(request("zip bundle.zip sources", workspace.path(), state.path()))
        .await
        .unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Failed);
    assert_eq!(
        result.runtime_error.as_ref().map(|error| &error.code),
        Some(&ErrorCode::IoDenied)
    );
    assert!(!workspace.path().join("bundle.zip").exists());
    assert!(inserted.exists());
    assert!(!file_read_paths(&requests.lock().unwrap()).contains(&inserted));
}

/// Windows junctions are reparse points that must be detected by attribute,
/// not by `file_type().is_symlink()` alone: whether a junction reports as an
/// ordinary symlink is toolchain-dependent, and non-symlink reparse types
/// never report as one. The shared reparse check is the same detection the
/// `du` traversal was converged onto. A collector relying on `is_symlink()`
/// alone would follow an unapproved junction wherever it reports as a plain
/// directory: the archive would gain aliased members read through a path no
/// authorization step had examined.
#[cfg(windows)]
#[tokio::test]
async fn archive_creation_refuses_windows_junction_descendants() {
    for command in ["zip bundle.zip sources", "tar -cf bundle.tar sources"] {
        let workspace = tempfile::tempdir().unwrap();
        let state = tempfile::tempdir().unwrap();
        let sources = workspace.path().join("sources");
        let real = sources.join("real");
        std::fs::create_dir_all(&real).unwrap();
        std::fs::write(real.join("data.bin"), vec![b'x'; 1024]).unwrap();
        let junction = sources.join("junction");
        let junction_arg = junction.to_string_lossy().into_owned();
        let target_arg = real.to_string_lossy().into_owned();
        create_test_junction(junction_arg, target_arg);
        let requests = Arc::new(Mutex::new(Vec::new()));

        let result = runtime("never-denied.bin", requests)
            .execute(request(command, workspace.path(), state.path()))
            .await
            .unwrap();

        assert_eq!(result.outcome, ExecutionOutcome::Failed, "command: {command}");
        let error = result.runtime_error.expect("a failed archive must carry its error");
        assert_eq!(error.code, ErrorCode::IoDenied, "command: {command}");
        assert!(
            error.message.contains("junction"),
            "the refusal must name the junction, got: {} ({command})",
            error.message
        );
        assert!(
            !workspace.path().join(if command.starts_with("zip") { "bundle.zip" } else { "bundle.tar" }).exists(),
            "no archive may be written from a tree containing an unapproved junction: {command}"
        );
    }
}

#[tokio::test]
async fn c29_recursive_rm_authorizes_descendants_without_following_links() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let tree = std::fs::canonicalize(workspace.path()).unwrap().join("tree");
    std::fs::create_dir_all(tree.join("nested")).unwrap();
    std::fs::write(tree.join("root.txt"), b"root").unwrap();
    std::fs::write(tree.join("nested/child.txt"), b"child").unwrap();
    std::fs::write(state.path().join("outside.txt"), b"outside").unwrap();
    let outside_link = tree.join("outside-link");
    #[cfg(unix)]
    std::os::unix::fs::symlink(state.path(), &outside_link).unwrap();
    #[cfg(windows)]
    {
        let link_arg = outside_link.to_string_lossy().into_owned();
        let target_arg = state.path().to_string_lossy().into_owned();
        create_test_junction(link_arg, target_arg);
    }

    let requests = Arc::new(Mutex::new(Vec::new()));
    let result = runtime("not-denied", requests.clone())
        .execute(request("rm -rf tree", workspace.path(), state.path()))
        .await
        .unwrap();

    assert_eq!(
        result.outcome,
        ExecutionOutcome::Completed,
        "{result:?}; root={}, nested={}, child={}, junction={}, root-file={}",
        tree.exists(),
        tree.join("nested").exists(),
        tree.join("nested/child.txt").exists(),
        outside_link.exists(),
        tree.join("root.txt").exists()
    );
    assert!(!tree.exists());
    assert_eq!(std::fs::read(state.path().join("outside.txt")).unwrap(), b"outside");

    let delete_paths = requests
        .lock()
        .unwrap()
        .iter()
        .filter_map(|request| match request {
            AuthorizationRequest::FileDelete { path, .. } => Some(path.clone()),
            _ => None,
        })
        .collect::<Vec<_>>();
    let expected = [
        tree.clone(),
        tree.join("root.txt"),
        tree.join("nested"),
        tree.join("nested/child.txt"),
    ];
    for path in expected {
        assert!(
            delete_paths.contains(&path),
            "missing delete authorization for {path:?}: {delete_paths:?}"
        );
    }
    assert!(!delete_paths.contains(&state.path().join("outside.txt")));
    assert!(delete_paths.contains(&outside_link));
}

#[tokio::test]
async fn c29_rm_force_does_not_suppress_policy_denial() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    std::fs::write(workspace.path().join("locked.txt"), b"keep").unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));

    let result = runtime("locked.txt", requests.clone())
        .execute(request("rm -f locked.txt", workspace.path(), state.path()))
        .await
        .unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Denied);
    assert_eq!(result.shell_exit_code, None);
    assert_eq!(
        result.runtime_error.as_ref().map(|error| &error.code),
        Some(&ErrorCode::PolicyDenied)
    );
    assert!(workspace.path().join("locked.txt").exists());
    assert!(requests.lock().unwrap().iter().any(|request| matches!(
        request,
        AuthorizationRequest::FileDelete { path, .. }
            if path.file_name().and_then(|name| name.to_str()) == Some("locked.txt")
    )));
}

#[tokio::test]
async fn c29_touch_timestamp_authorizes_only_its_file_operand() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));

    let result = runtime("not-denied", requests.clone())
        .execute(
            request(
                "touch -t 202608040000 stamped.txt",
                workspace.path(),
                state.path(),
            ),
        )
        .await
        .unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Completed, "{result:?}");
    let writes = requests
        .lock()
        .unwrap()
        .iter()
        .filter_map(|request| match request {
            AuthorizationRequest::FileWrite { path, .. } => Some(path.clone()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(
        writes,
        vec![std::fs::canonicalize(workspace.path()).unwrap().join("stamped.txt")]
    );
}

#[tokio::test]
async fn c29_recursive_rm_denial_on_a_descendant_prevents_all_mutation() {
    let workspace = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    std::fs::create_dir_all(workspace.path().join("tree/nested")).unwrap();
    std::fs::write(workspace.path().join("tree/nested/child.txt"), b"keep").unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));

    let result = runtime("child.txt", requests.clone())
        .execute(request("rm -rf tree", workspace.path(), state.path()))
        .await
        .unwrap();

    assert_eq!(result.outcome, ExecutionOutcome::Denied);
    assert_eq!(result.shell_exit_code, None);
    assert_eq!(
        result.runtime_error.as_ref().map(|error| &error.code),
        Some(&ErrorCode::PolicyDenied)
    );
    assert!(workspace.path().join("tree/nested/child.txt").is_file());
    let paths = requests
        .lock()
        .unwrap()
        .iter()
        .filter_map(|request| match request {
            AuthorizationRequest::FileDelete { path, .. } => Some(path.clone()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert!(paths.iter().any(|path| path.ends_with("tree/nested/child.txt")));
}
