//! Code Dweller read authority for symbol-plane source reads.
//!
//! The symbol runtime reads project sources through a
//! [`flint_symbols::SymbolWorkspaceReader`]. Its own deny-all policy engine
//! does not guard those reads — that engine exists because the symbol plane
//! never runs scripts — so the read boundary has to be supplied here.
//!
//! # Why a bound handle
//!
//! Canonicalizing a path and then reading it by name leaves a window: the
//! entry can be replaced with a reparse point between the check and the read,
//! and the read then follows it somewhere else. This reader therefore opens
//! through `crate::flint::search::open_read`, which binds a verified handle to
//! the physical file the OS selected and does not follow reparse entries. The
//! bytes come from that handle, so the file that was authorized is the file
//! that is read.
//!
//! # Checks applied to every read
//!
//! 1. **Lexical containment.** A relative path resolves against the served
//!    root; an absolute path must already be inside it.
//! 2. **Bound-identity containment.** The host's `authorize_runtime_read`
//!    re-checks the identity of the path actually being opened against the
//!    served root, so a reparse entry inside the project cannot redirect the
//!    read outside it.
//! 3. **Current session authority.** The same hook re-authorizes through
//!    `flint_host::authorize_session_runtime_read`, which resolves the
//!    session's *current* assignment and read scope. A session that was
//!    closed, rebound to another workspace, or narrowed since the server
//!    started therefore cannot keep reading through it.
//! 4. **Protected boundary.** That helper is a filesystem *scope* check: it
//!    returns early once the target is inside the authorized root, so it does
//!    not by itself decide whether a protected path may be read. The hook
//!    therefore also classifies the opened path as a `read_file` action and
//!    refuses a protected boundary outright.
//!
//! # Known limitation
//!
//! The ordinary file tools authorize a protected read with a per-request
//! `NativeReadGrant` receipt minted by the broker. No such receipt is plumbed
//! into the symbol plane, so this reader cannot honour one: a protected path
//! inside an allowed root is refused rather than read. That is deliberately
//! conservative. The alternative is leaking protected or custom-denied sources
//! through pathless workspace-symbol results, which the outer request preflight
//! cannot catch because those paths come back from the server rather than from
//! the caller.
//!
//! # Size
//!
//! A semantic source read is never truncated: a file larger than
//! [`MAX_SOURCE_BYTES`] is refused, because a truncated source would produce
//! wrong symbol positions rather than a visible failure.

use async_trait::async_trait;
use flint_symbols::{SymbolError, SymbolErrorCode, SymbolWorkspaceReader, SymbolWorkspaceTreeReader, VersionedFile};
use std::io::Read;
use std::path::{Path, PathBuf};

/// Largest source file this reader will hand to the symbol runtime.
///
/// Refusing is deliberate: truncating a source would shift every symbol
/// position after the cut, which is worse than a visible failure.
pub(crate) const MAX_SOURCE_BYTES: u64 = 8 * 1024 * 1024;

/// True when `identity` names Code Dweller's own state rather than project
/// sources.
///
/// The semantic plane is the one read path whose targets come back from a
/// language server instead of from the caller, so it cannot lean on the
/// per-request receipt the ordinary file tools mint. Everything under the data
/// root is therefore app state here, with one carve-out: isolated worker
/// checkouts live under `<data_root>/worker-workspaces`, and those are ordinary
/// project sources that a delegated run must still be able to read.
pub(crate) fn is_app_internal_state(
    paths: &crate::paths::CodeDwellerPaths,
    identity: &str,
) -> bool {
    let data_root = crate::path_safety::resolve_for_containment(&paths.data_root);
    if !crate::path_safety::is_within(identity, &data_root) {
        return false;
    }
    let managed = crate::path_safety::resolve_for_containment(
        &paths.data_root.join("worker-workspaces"),
    );
    !crate::path_safety::is_within(identity, &managed)
}

/// Reads project sources only while the owning session still holds read
/// authority for them.
pub(crate) struct CodeDwellerWorkspaceReader {
    paths: crate::paths::CodeDwellerPaths,
    session_id: Option<String>,
    /// The served project root, as the runtime was opened with it.
    root: PathBuf,
    /// The same root after on-disk resolution, used for containment.
    canonical_root: PathBuf,
}

impl CodeDwellerWorkspaceReader {
    pub(crate) fn new(
        paths: crate::paths::CodeDwellerPaths,
        session_id: &str,
        root: PathBuf,
    ) -> Result<Self, SymbolError> {
        let canonical_root = std::fs::canonicalize(&root).map_err(|error| {
            SymbolError::new(
                SymbolErrorCode::SourceUnreadable,
                format!("resolve symbol workspace root: {error}"),
            )
        })?;
        Ok(Self {
            paths,
            session_id: Some(session_id.to_owned()),
            root,
            canonical_root,
        })
    }

    /// Test the read boundary for an enabled project without a chat session.
    #[cfg(test)]
    pub(crate) fn for_enabled_project(
        paths: crate::paths::CodeDwellerPaths,
        root: PathBuf,
    ) -> Result<Self, SymbolError> {
        let canonical_root = std::fs::canonicalize(&root).map_err(|error| {
            SymbolError::new(SymbolErrorCode::SourceUnreadable, format!("resolve project: {error}"))
        })?;
        let text = canonical_root.to_str().ok_or_else(|| {
            SymbolError::new(SymbolErrorCode::SourceUnreadable, "project root is not Unicode")
        })?;
        let registered = crate::sessions::is_registered_project(&paths, text)
            .map_err(|error| SymbolError::new(SymbolErrorCode::SourceUnreadable, format!("read projects: {error:?}")))?;
        let enabled = crate::project_lsp::preference(&paths, text).is_ok_and(|entry| entry.enabled);
        if !registered || !enabled {
            return Err(SymbolError::new(SymbolErrorCode::ToolsDisabled, "project is not registered and enabled for LSP"));
        }
        Ok(Self { paths, session_id: None, root, canonical_root })
    }

    /// Resolve one requested path to a candidate inside the served root.
    ///
    /// This is the lexical gate only. The authoritative containment check runs
    /// against the identity of the path actually opened, inside
    /// [`SymbolReadHost::authorize_runtime_read`].
    fn resolve(&self, path: &Path) -> Result<PathBuf, SymbolError> {
        let candidate = if path.is_absolute() {
            path.to_path_buf()
        } else {
            self.root.join(path)
        };
        let identity = crate::path_safety::resolve_for_containment(&candidate);
        let root_identity = crate::path_safety::resolve_for_containment(&self.root);
        if !crate::path_safety::is_within(&identity, &root_identity) {
            return Err(SymbolError::new(
                SymbolErrorCode::PathOutsideProject,
                format!(
                    "symbol source path is outside the project workspace: {}",
                    path.display()
                ),
            ));
        }
        Ok(candidate)
    }

    /// Whether `identity` is inside the served root.
    fn identity_in_root(&self, identity: &str) -> bool {
        let root_identity = crate::path_safety::resolve_for_containment(&self.canonical_root);
        crate::path_safety::is_within(identity, &root_identity)
            || crate::path_safety::is_within(
                identity,
                &crate::path_safety::resolve_for_containment(&self.root),
            )
    }
}

/// Minimal host for the bound-read lane.
///
/// It grants no network, no capability and no write authority: it exists only
/// so `crate::flint::search::open_read` can bind a verified handle and consult
/// Code Dweller's current read scope.
struct SymbolReadHost<'a> {
    reader: &'a CodeDwellerWorkspaceReader,
}

impl crate::flint::host::FlintHost for SymbolReadHost<'_> {
    fn path_identity(&self, path: &Path) -> String {
        crate::path_safety::resolve_for_containment(path)
    }

    fn normalize_path(&self, raw: &str) -> String {
        crate::path_safety::normalize(raw)
    }

    fn identity_within(&self, target: &str, root: &str) -> bool {
        crate::path_safety::is_within(target, root)
    }

    fn authorize_egress(&self, _url: &str, _host: &str) -> Result<(), String> {
        Err("symbol source reads have no network authority".into())
    }

    fn capability_request(&self, _request: &crate::flint::host::CapabilityRequest) {}

    fn disk_space(&self, path: &Path) -> Result<(u64, u64), String> {
        crate::flint::host::disk_space_standalone(path)
    }

    /// Re-check the served root and the session's current read scope for the
    /// path actually being opened.
    fn authorize_runtime_read(&self, identity: &str, logical: &Path) -> std::io::Result<()> {
        if !self.reader.identity_in_root(identity) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!(
                    "symbol source path resolves outside the project workspace: {}",
                    logical.display()
                ),
            ));
        }
        // Code Dweller's own state is never a project source. This must run
        // before the assignment scope check below, because that check returns
        // early once the target is inside the authorized root: a session
        // assigned to a directory inside the data root would otherwise read
        // app-internal state through the semantic plane.
        if is_app_internal_state(&self.reader.paths, identity) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!(
                    "protected_boundary_denied(boundary=project_lsp_source): {} is Code Dweller's own state, not project sources; use the ordinary file tools, which carry a per-request read receipt",
                    logical.display()
                ),
            ));
        }
        // The session's *current* project must still be the served root. The
        // assignment record alone is not enough: a session rebound to another
        // workspace keeps a stale assignment snapshot, and a runtime opened for
        // the old project must stop serving it.
        if let Some(session_id) = self.reader.session_id.as_deref() {
        if let Some(current) =
            crate::sessions::session_workspace_root(&self.reader.paths, session_id)
                .ok()
                .flatten()
        {
            let current_identity = crate::path_safety::resolve_for_containment(Path::new(&current));
            let served = crate::path_safety::resolve_for_containment(&self.reader.root);
            if !crate::path_safety::is_within(&served, &current_identity) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!(
                        "read_authority_denied(boundary=project_lsp_source): the session was rebound to {current} and no longer serves {}",
                        served
                    ),
                ));
            }
        }
        // Scope check: the session's current assignment and read scope. This
        // returns early once the target is inside the authorized root, so it is
        // not a complete protected-path decision on its own.
        crate::flint_host::authorize_session_runtime_read(
            &self.reader.paths,
            session_id,
            None,
            identity,
            logical,
        )?;
        } else if !crate::project_lsp::preference(
            &self.reader.paths, &self.reader.canonical_root.to_string_lossy(),
        ).is_ok_and(|entry| entry.enabled) {
            return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "project LSP was disabled during detection"));
        }
        // Protected-boundary check. No per-request `NativeReadGrant` receipt is
        // plumbed into the symbol plane, so a protected path is refused rather
        // than read: the ordinary file tools are the supported way to read one,
        // because they carry that receipt.
        let classification = crate::protected_boundary::classify_action(
            "read_file",
            &std::collections::BTreeMap::from([(
                "path".to_string(),
                serde_json::json!(identity),
            )]),
            &self.reader.paths,
        );
        if classification.protected_boundary {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!(
                    "protected_boundary_denied(boundary=project_lsp_source): {} is a protected path; use the ordinary file tools, which carry a per-request read receipt",
                    logical.display()
                ),
            ));
        }
        Ok(())
    }
}

#[async_trait]
impl SymbolWorkspaceReader for CodeDwellerWorkspaceReader {
    async fn read_versioned(&self, path: &Path) -> Result<VersionedFile, SymbolError> {
        let candidate = self.resolve(path)?;
        let host = SymbolReadHost { reader: self };
        // Binds a verified handle to the physical file and authorizes it
        // through the host above. The bytes below come from that handle, so a
        // reparse replacement after this point cannot redirect the read.
        let file = crate::flint::search::open_read(&host, &candidate).map_err(|error| {
            SymbolError::new(
                SymbolErrorCode::SourceUnreadable,
                format!(
                    "read_authority_denied(boundary=project_lsp_source): {}",
                    error.message
                ),
            )
        })?;
        // Refuse oversize rather than truncate: a truncated source would shift
        // every symbol position after the cut.
        let mut bytes = Vec::new();
        file.take(MAX_SOURCE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| {
                SymbolError::new(
                    SymbolErrorCode::SourceUnreadable,
                    format!("read symbol source {}: {error}", candidate.display()),
                )
            })?;
        if bytes.len() as u64 > MAX_SOURCE_BYTES {
            return Err(SymbolError::new(
                SymbolErrorCode::SourceUnreadable,
                format!(
                    "symbol source exceeds the {MAX_SOURCE_BYTES} byte semantic read limit: {}",
                    candidate.display()
                ),
            ));
        }
        Ok(VersionedFile::from_bytes(bytes, None))
    }
}

#[async_trait]
impl SymbolWorkspaceTreeReader for CodeDwellerWorkspaceReader {
    async fn list_dir(&self, path: &Path) -> Result<Vec<(PathBuf, bool)>, SymbolError> {
        use crate::flint::host::FlintHost;
        let candidate = self.resolve(path)?;
        let host = SymbolReadHost { reader: self };
        let tree = crate::flint::search::open_read_tree(&host, &candidate)
            .map_err(|error| SymbolError::new(SymbolErrorCode::SourceUnreadable, error.message))?;
        let mut entries = Vec::new();
        for entry in tree.read_dir(Path::new("."))
            .map_err(|error| SymbolError::new(SymbolErrorCode::SourceUnreadable, error.message))?
        {
            if entry.is_reparse() { continue; }
            let child = candidate.join(entry.file_name());
            let identity = crate::path_safety::resolve_for_containment(&child);
            if host.authorize_runtime_read(&identity, &child).is_ok() {
                entries.push((child, entry.is_dir()));
            }
        }
        Ok(entries)
    }

    async fn read_capped(&self, path: &Path, max_bytes: usize) -> Result<Vec<u8>, SymbolError> {
        let candidate = self.resolve(path)?;
        let host = SymbolReadHost { reader: self };
        let file = crate::flint::search::open_read(&host, &candidate)
            .map_err(|error| SymbolError::new(SymbolErrorCode::SourceUnreadable, error.message))?;
        let mut bytes = Vec::new();
        file.take(max_bytes as u64).read_to_end(&mut bytes)
            .map_err(|error| SymbolError::new(SymbolErrorCode::SourceUnreadable, error.to_string()))?;
        Ok(bytes)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A real session registered through the real assignment machinery, bound
    /// to a disposable project. The controlled read lane requires an assigned
    /// owner with a workspace mutation domain.
    struct Fixture {
        _temp: tempfile::TempDir,
        paths: crate::paths::CodeDwellerPaths,
        session: String,
        project: PathBuf,
    }

    fn fixture() -> Fixture {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("proj");
        std::fs::create_dir_all(project.join("src")).unwrap();
        std::fs::write(project.join("src/lib.ts"), "export const value = 1;\n").unwrap();
        let paths = crate::paths::CodeDwellerPaths::for_data_root(temp.path().join("app"));
        paths.ensure_directories().unwrap();
        let session = format!("sess-lsp-workspace-{}", uuid::Uuid::new_v4().simple());
        crate::sessions::ensure_session(&paths, &session, "LSP workspace").unwrap();
        crate::sessions::set_session_permission_mode(&paths, &session, "fafo").unwrap();
        crate::sessions::set_session_workspace_root_raw(
            &paths,
            &session,
            Some(project.to_string_lossy().into_owned()),
        )
        .unwrap();
        crate::workspace_assignment::update_session_workspace_policy(
            &paths, &session, 1, false, false,
        )
        .unwrap();
        crate::workspace_assignment::bind_session_for_project_operation(
            &paths,
            &session,
            None,
            crate::workspace_assignment::ProjectOperation::MainTurn,
        )
        .unwrap()
        .expect("the read lane requires a real Main assignment");
        Fixture {
            _temp: temp,
            paths,
            session,
            project,
        }
    }

    fn reader(fixture: &Fixture) -> CodeDwellerWorkspaceReader {
        CodeDwellerWorkspaceReader::new(
            fixture.paths.clone(),
            &fixture.session,
            fixture.project.clone(),
        )
        .unwrap()
    }

    #[tokio::test]
    async fn operator_detection_requires_a_registered_enabled_project_and_stops_on_disable() {
        let temp = tempfile::tempdir().unwrap();
        let project = temp.path().join("project");
        std::fs::create_dir_all(project.join("src")).unwrap();
        std::fs::write(project.join("src/lib.ts"), "export const value = 1;\n").unwrap();
        let paths = crate::paths::CodeDwellerPaths::for_data_root(temp.path().join("app"));
        paths.ensure_directories().unwrap();
        let root = project.to_str().unwrap();
        crate::project_lsp::set_test_enabled(&paths, true).unwrap();
        assert!(CodeDwellerWorkspaceReader::for_enabled_project(paths.clone(), project.clone()).is_err());
        crate::sessions::registered_project_root(&paths, root).unwrap();
        let reader = CodeDwellerWorkspaceReader::for_enabled_project(paths.clone(), project.clone()).unwrap();
        assert!(reader.list_dir(&project).await.unwrap().iter().any(|(path, _)| path.ends_with("src")));
        assert!(reader.list_dir(temp.path()).await.is_err());
        crate::project_lsp::set_test_enabled(&paths, false).unwrap();
        assert!(reader.list_dir(&project).await.is_err());
        assert!(CodeDwellerWorkspaceReader::for_enabled_project(paths, project).is_err());
    }

    /// Create a file symlink, or report that this host will not allow one.
    fn symlink_file(target: &Path, link: &Path) -> bool {
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_file(target, link).is_ok()
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reads_a_source_file_inside_the_served_root() {
        let fixture = fixture();
        let reader = reader(&fixture);
        let file = reader
            .read_versioned(Path::new("src/lib.ts"))
            .await
            .expect("an authorized session reads its own project");
        assert_eq!(file.bytes, b"export const value = 1;\n");
        // An absolute path inside the root is accepted too.
        let absolute = fixture.project.join("src/lib.ts");
        let file = reader
            .read_versioned(&absolute)
            .await
            .expect("an absolute path inside the root is accepted");
        assert_eq!(file.bytes, b"export const value = 1;\n");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn refuses_a_path_outside_the_served_root() {
        let fixture = fixture();
        let reader = reader(&fixture);
        let outside = fixture.project.parent().unwrap().join("elsewhere.ts");
        std::fs::write(&outside, "secret\n").unwrap();
        let error = reader
            .read_versioned(&outside)
            .await
            .expect_err("a path outside the root must be refused");
        assert_eq!(error.code, SymbolErrorCode::PathOutsideProject);
        let error = reader
            .read_versioned(Path::new("../elsewhere.ts"))
            .await
            .expect_err("a relative escape must be refused");
        assert_eq!(error.code, SymbolErrorCode::PathOutsideProject);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn refuses_a_symlink_that_escapes_the_root() {
        let fixture = fixture();
        let reader = reader(&fixture);
        let outside = fixture.project.parent().unwrap().join("outside.ts");
        std::fs::write(&outside, "secret\n").unwrap();
        if !symlink_file(&outside, &fixture.project.join("src/link.ts")) {
            eprintln!("skipping: this host cannot create a symlink for the escape test");
            return;
        }
        let error = reader
            .read_versioned(Path::new("src/link.ts"))
            .await
            .expect_err("a symlink escaping the root must be refused");
        assert_eq!(error.code, SymbolErrorCode::PathOutsideProject);
    }

    /// A source that is replaced by an escaping reparse entry *after* it was
    /// legitimately readable must not become a read outside the project.
    ///
    /// This is the replacement case, not the static escape case: the same path
    /// is first a real in-project file and then a link pointing elsewhere.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn refuses_a_source_replaced_by_an_escaping_reparse_entry() {
        let fixture = fixture();
        let reader = reader(&fixture);
        let target = fixture.project.join("src/replaced.ts");
        std::fs::write(&target, "export const inside = 1;\n").unwrap();
        let file = reader
            .read_versioned(Path::new("src/replaced.ts"))
            .await
            .expect("the real in-project file reads");
        assert_eq!(file.bytes, b"export const inside = 1;\n");

        let outside = fixture.project.parent().unwrap().join("outside.ts");
        std::fs::write(&outside, "secret\n").unwrap();
        std::fs::remove_file(&target).unwrap();
        if !symlink_file(&outside, &target) {
            eprintln!("skipping: this host cannot create a symlink for the replacement test");
            return;
        }
        let error = reader
            .read_versioned(Path::new("src/replaced.ts"))
            .await
            .expect_err("a source replaced by an escaping link must be refused");
        assert_eq!(error.code, SymbolErrorCode::PathOutsideProject);
    }

    /// A source larger than the semantic limit is refused, never truncated.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn refuses_an_oversize_source_instead_of_truncating() {
        let fixture = fixture();
        let reader = reader(&fixture);
        let big = fixture.project.join("src/big.ts");
        std::fs::write(&big, vec![b'a'; MAX_SOURCE_BYTES as usize + 1]).unwrap();
        let error = reader
            .read_versioned(Path::new("src/big.ts"))
            .await
            .expect_err("an oversize source must be refused");
        assert_eq!(error.code, SymbolErrorCode::SourceUnreadable);
        assert!(
            error.message.contains("semantic read limit"),
            "the refusal must name the limit: {}",
            error.message
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn refuses_a_session_with_no_read_authority() {
        let fixture = fixture();
        let reader = CodeDwellerWorkspaceReader::new(
            fixture.paths.clone(),
            "sess-never-registered",
            fixture.project.clone(),
        )
        .unwrap();
        let error = reader
            .read_versioned(Path::new("src/lib.ts"))
            .await
            .expect_err("a session with no assignment has no read authority");
        assert_eq!(error.code, SymbolErrorCode::SourceUnreadable);
        assert!(
            error.message.contains("read_authority_denied"),
            "the refusal must name the boundary: {}",
            error.message
        );
        assert!(reader.list_dir(&fixture.project).await.is_err());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn refuses_a_session_rebound_to_another_workspace() {        let fixture = fixture();
        let reader = reader(&fixture);
        let elsewhere = fixture.project.parent().unwrap().join("other");
        std::fs::create_dir_all(&elsewhere).unwrap();
        crate::sessions::set_session_workspace_root_raw(
            &fixture.paths,
            &fixture.session,
            Some(elsewhere.to_string_lossy().into_owned()),
        )
        .unwrap();
        let error = reader
            .read_versioned(Path::new("src/lib.ts"))
            .await
            .expect_err("a rebound session loses the old project's read authority");
        assert_eq!(error.code, SymbolErrorCode::SourceUnreadable);
        assert!(reader.list_dir(&fixture.project).await.is_err());
    }

    /// The predicate the reader relies on: a source inside the app's own data
    /// root is Code Dweller state, never project sources.
    ///
    /// This is deliberately the reader's own rule rather than
    /// `protected_boundary::classify_action`. That classifier labels the
    /// specific protected boundaries the ordinary file tools broker (boot,
    /// souls, sessions, logs, config); widening it to the whole data root would
    /// make reading `skills/` and `knowledge/` need approval on every call. The
    /// semantic plane needs the broader rule because the paths it serves come
    /// back from the language server instead of from the caller.
    #[test]
    fn app_internal_sources_are_never_project_sources() {
        let temp = tempfile::tempdir().unwrap();
        let paths = crate::paths::CodeDwellerPaths::for_data_root(temp.path().join("app"));
        paths.ensure_directories().unwrap();
        let internal = paths.data_root.join("protected-proj/src/secret.ts");
        assert!(
            is_app_internal_state(&paths, &crate::path_safety::resolve_for_containment(&internal)),
            "an app-internal source must never be served as project sources"
        );
        // An isolated worker checkout is a project, not app state.
        let checkout = paths
            .data_root
            .join("worker-workspaces/run-1/workspace/src/lib.ts");
        assert!(
            !is_app_internal_state(&paths, &crate::path_safety::resolve_for_containment(&checkout)),
            "an isolated worker checkout is ordinary project source"
        );
        // So is an ordinary project outside the data root.
        let project = temp.path().join("proj/src/lib.ts");
        assert!(
            !is_app_internal_state(&paths, &crate::path_safety::resolve_for_containment(&project)),
            "a project outside the data root is not app state"
        );
    }

    /// A protected source *inside* the served root must be refused. This is the
    /// case the outer request preflight cannot catch: the path is returned by
    /// the language server, not supplied by the caller.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn refuses_a_protected_source_inside_the_served_root() {
        let temp = tempfile::tempdir().unwrap();
        let paths = crate::paths::CodeDwellerPaths::for_data_root(temp.path().join("app"));
        paths.ensure_directories().unwrap();
        // Serve a directory inside the app's own data root, so the served root
        // contains a protected path.
        let project = paths.data_root.join("protected-proj");
        std::fs::create_dir_all(project.join("src")).unwrap();
        std::fs::write(project.join("src/secret.ts"), "export const s = 1;\n").unwrap();
        let session = format!("sess-lsp-protected-{}", uuid::Uuid::new_v4().simple());
        crate::sessions::ensure_session(&paths, &session, "LSP protected").unwrap();
        crate::sessions::set_session_permission_mode(&paths, &session, "fafo").unwrap();
        crate::sessions::set_session_workspace_root_raw(
            &paths,
            &session,
            Some(project.to_string_lossy().into_owned()),
        )
        .unwrap();
        crate::workspace_assignment::update_session_workspace_policy(
            &paths, &session, 1, false, false,
        )
        .unwrap();
        crate::workspace_assignment::bind_session_for_project_operation(
            &paths,
            &session,
            None,
            crate::workspace_assignment::ProjectOperation::MainTurn,
        )
        .unwrap()
        .expect("the read lane requires a real Main assignment");

        let reader =
            CodeDwellerWorkspaceReader::new(paths.clone(), &session, project.clone()).unwrap();
        let error = reader
            .read_versioned(Path::new("src/secret.ts"))
            .await
            .expect_err("a protected in-root source must be refused");
        assert_eq!(error.code, SymbolErrorCode::SourceUnreadable);
        // Either the scope check or the protected check may refuse first; both
        // are refusals, and neither reads the file.
        assert!(
            error.message.contains("protected_boundary_denied")
                || error.message.contains("read_authority_denied"),
            "the refusal must name a boundary: {}",
            error.message
        );
    }
}
