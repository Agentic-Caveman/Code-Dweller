//! Workspace-authorized host operations for restricted native descendants.

use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::{Path, PathBuf}, sync::Mutex};

#[derive(Debug, Clone)]
struct ScopeRoot {
    path: PathBuf,
    identity: (u64, u64),
}

/// Per-launch runtime facades are removed after their process exits. Their
/// previously bound SID roots must be retired, never reused or resurrected.
/// Ordinary workspace roots are deliberately excluded from this rule.
fn is_execution_facade_root(path: &Path) -> bool {
    let Some(parent) = path.parent().and_then(Path::file_name) else { return false; };
    if !parent.to_string_lossy().eq_ignore_ascii_case("worker-runtime") { return false; }
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else { return false; };
    let Some(id) = name.strip_prefix("execution-owner-") else { return false; };
    id.len() == 32 && id.bytes().all(|byte| byte.is_ascii_hexdigit())
}

#[derive(Debug, Clone)]
pub(crate) struct BrokerAuthority {
    readable: Vec<ScopeRoot>,
    writable: Vec<ScopeRoot>,
}

impl BrokerAuthority {
    pub(crate) fn new(readable: Vec<PathBuf>, writable: Vec<PathBuf>) -> Result<Self, String> {
        let capture = |paths: Vec<PathBuf>| paths.into_iter().map(|path| {
            crate::flint::host::check_reparse_safe(&path)?;
            let path = path.canonicalize().map_err(|error| format!("broker scope: {error}"))?;
            if !path.is_dir() { return Err("broker authority requires an existing directory".to_string()); }
            Ok(ScopeRoot { identity: directory_identity(&path)?, path })
        }).collect::<Result<Vec<_>, String>>();
        Ok(Self { readable: capture(readable)?, writable: capture(writable)? })
    }

    pub(crate) fn authorize_path(&self, path: &Path, write: bool) -> Result<(), String> {
        if !path.is_absolute() { return Err("native_broker_authority_denied: absolute target required".to_string()); }
        crate::flint::host::check_reparse_safe(path)?;
        let target = crate::flint::host::path_identity_standalone(path);
        let roots = if write { &self.writable } else { &self.readable };
        for root in roots {
            crate::flint::host::check_reparse_safe(&root.path)?;
            if directory_identity(&root.path)? != root.identity {
                return Err("native_broker_authority_denied: workspace identity changed".to_string());
            }
            let identity = crate::flint::host::path_identity_standalone(&root.path);
            if crate::flint::host::identity_within_standalone(&target, &identity) { return Ok(()); }
        }
        Err(format!("native_broker_authority_denied: {} is outside the authorized {} roots", path.display(), if write { "write" } else { "read" }))
    }
}

#[cfg(windows)]
fn directory_identity(path: &Path) -> Result<(u64, u64), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::{Foundation::{CloseHandle, GetLastError, INVALID_HANDLE_VALUE}, Storage::FileSystem::{CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING}};
    let wide = path.as_os_str().encode_wide().chain(std::iter::once(0)).collect::<Vec<_>>();
    unsafe {
        let handle = CreateFileW(wide.as_ptr(), FILE_READ_ATTRIBUTES, FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE, std::ptr::null(), OPEN_EXISTING, FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT, std::ptr::null_mut());
        if handle == INVALID_HANDLE_VALUE { return Err(format!("broker directory identity open: {}", GetLastError())); }
        let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
        let ok = GetFileInformationByHandle(handle, &mut info);
        let error = GetLastError();
        CloseHandle(handle);
        if ok == 0 { return Err(format!("broker directory identity: {error}")); }
        Ok((info.dwVolumeSerialNumber as u64, ((info.nFileIndexHigh as u64) << 32) | info.nFileIndexLow as u64))
    }
}

#[cfg(unix)]
fn directory_identity(path: &Path) -> Result<(u64, u64), String> {
    use std::os::unix::fs::MetadataExt;
    let metadata = std::fs::metadata(path).map_err(|error| error.to_string())?;
    Ok((metadata.dev(), metadata.ino()))
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct BrokerRequest {
    nonce: String,
    id: String,
    operation: BrokerOperation,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum BrokerOperation {
    IssueSid {},
    BindWorkspace { sid: String, paths: Vec<PathBuf> },
    AccessCheck { sid: String, path: PathBuf, desired_access: u32 },
    PublishExecutable { source: PathBuf, destination: PathBuf },
    DeriveToken { cwd: PathBuf, workspace_sid: Option<String>, source_workspace_sid: Option<String> },
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
enum BrokerFrame {
    Sid { sid: String },
    Bound {},
    Access { allowed: bool, granted: u32 },
    Published {},
    Token { handle: u64 },
    Error { error: String },
}

#[derive(Debug)]
struct WorkspaceCapabilities {
    authority: BrokerAuthority,
    issued: Mutex<BTreeMap<String, Option<BrokerAuthority>>>,
}

impl WorkspaceCapabilities {
    fn new(authority: BrokerAuthority) -> Self {
        Self { authority, issued: Mutex::new(BTreeMap::new()) }
    }

    fn record_issued(&self, sid: String) -> Result<(), String> {
        let mut issued = self.issued.lock().map_err(|_| "broker capability registry poisoned")?;
        if issued.len() >= 16384 { return Err("native_broker_limit: too many workspace capabilities".to_string()); }
        if issued.contains_key(&sid) { return Err("native_broker_authority_denied: duplicate capability SID".to_string()); }
        issued.insert(sid, None);
        Ok(())
    }

    fn bind(&self, sid: &str, paths: Vec<PathBuf>) -> Result<(), String> {
        if paths.is_empty() { return Err("native_broker_authority_denied: workspace binding is empty".to_string()); }
        for path in &paths { self.authority.authorize_path(path, true)?; }
        let binding = BrokerAuthority::new(paths.clone(), paths)?;
        let mut issued = self.issued.lock().map_err(|_| "broker capability registry poisoned")?;
        let slot = issued.get_mut(sid).ok_or("native_broker_authority_denied: SID was not issued for this execution")?;
        if let Some(existing) = slot.as_mut() {
            // Never repair a replaced/reparsed old workspace by silently
            // appending another root to its capability.
            let mut expired_facades = Vec::new();
            for old in &existing.writable {
                match std::fs::symlink_metadata(&old.path) {
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound && is_execution_facade_root(&old.path) => {
                        expired_facades.push(old.path.clone());
                        continue;
                    }
                    Err(error) => return Err(format!("native_broker_authority_denied: bound root unavailable: {error}")),
                    Ok(_) => {}
                }
                crate::flint::host::check_reparse_safe(&old.path)?;
                if directory_identity(&old.path)? != old.identity {
                    return Err("native_broker_authority_denied: bound workspace identity changed".to_string());
                }
            }
            // Validate the complete extension before publishing any part of
            // it; one rejected sibling must not leave a partial capability.
            let mut extension = existing.clone();
            extension.writable.retain(|root| !expired_facades.contains(&root.path));
            extension.readable.retain(|root| !expired_facades.contains(&root.path));
            for root in &binding.writable {
                if extension.authorize_path(&root.path, true).is_ok() { continue; }
                // Only the actual DACL, independently verified by the host,
                // can prove that this SID was already granted write access.
                // The original execution authority was checked above, and
                // workspace children cannot invent a sibling grant.
                if !crate::agent_subprocess::native_broker_verified_workspace_write_grant(sid, &root.path)? {
                    return Err("native_broker_authority_denied: additional workspace root lacks a verified SID grant".to_string());
                }
                extension.writable.push(root.clone());
                extension.readable.push(root.clone());
            }
            *existing = extension;
            return Ok(());
        }
        *slot = Some(binding);
        Ok(())
    }

    fn authorize_workspace(&self, sid: &str, cwd: &Path) -> Result<(), String> {
        let issued = self.issued.lock().map_err(|_| "broker capability registry poisoned")?;
        let scope = issued.get(sid).and_then(Option::as_ref)
            .ok_or("native_broker_authority_denied: no authorized workspace binding for SID")?;
        scope.authorize_path(cwd, true)
    }
}

#[cfg(windows)]
mod windows {
    use super::*;
    use std::{cell::RefCell, collections::BTreeSet, sync::{Arc, atomic::{AtomicBool, Ordering}}, time::{Duration, Instant}};
    use windows_sys::Win32::{Foundation::{CloseHandle, DuplicateHandle, GetLastError, INVALID_HANDLE_VALUE, WAIT_TIMEOUT, DUPLICATE_SAME_ACCESS}, Storage::FileSystem::{CreateFileW, FILE_FLAG_OVERLAPPED, OPEN_EXISTING}, System::{JobObjects::IsProcessInJob, Pipes::{GetNamedPipeClientProcessId, GetNamedPipeServerProcessId, WaitNamedPipeW}, Threading::{GetCurrentProcess, GetCurrentProcessId, OpenProcess, WaitForSingleObject, PROCESS_DUP_HANDLE, PROCESS_QUERY_LIMITED_INFORMATION}}};

    pub(super) const ENDPOINT: &str = "CODE_DWELLER_NATIVE_BROKER_ENDPOINT";
    pub(super) const NONCE: &str = "CODE_DWELLER_NATIVE_BROKER_NONCE";
    pub(super) const OWNER: &str = "CODE_DWELLER_NATIVE_BROKER_OWNER_PID";
    const FRAME_TIMEOUT: Duration = Duration::from_secs(30);

    struct Handle(usize);
    impl Handle { fn raw(&self) -> *mut std::ffi::c_void { self.0 as *mut _ } }
    impl Drop for Handle { fn drop(&mut self) { unsafe { CloseHandle(self.raw()); } } }

    struct Pending {
        authority: BrokerAuthority,
        _temporary: Option<tempfile::TempDir>,
        temporary_path: PathBuf,
        revalidate: Option<crate::agent_subprocess::PreResumeAuthorityCheck>,
        root_workspace_sid: Option<String>,
        service: Mutex<Option<Arc<Service>>>,
    }

    struct RootOwner {
        process: Handle,
        job: Handle,
        principal: String,
        restricting_sids: Vec<String>,
    }

    struct Peer {
        process: Handle,
        token: Handle,
        principal: String,
        restricting_sids: Vec<String>,
    }

    struct Service {
        endpoint: String,
        nonce: String,
        capabilities: WorkspaceCapabilities,
        owner: Mutex<Option<RootOwner>>,
        stopped: AtomicBool,
        used_requests: Mutex<BTreeSet<String>>,
        revalidate: Option<crate::agent_subprocess::PreResumeAuthorityCheck>,
    }

    thread_local! {
        static PENDING: RefCell<Option<Arc<Pending>>> = const { RefCell::new(None) };
        static DELEGATED_JOB: RefCell<Option<usize>> = const { RefCell::new(None) };
        static DELEGATED_TOKEN: RefCell<Option<usize>> = const { RefCell::new(None) };
    }

    fn failure(error: impl std::fmt::Display) -> String { format!("native_broker_failure: {error}") }

    fn write_frame(handle: *mut std::ffi::c_void, frame: &BrokerFrame) -> Result<(), String> {
        let bytes = serde_json::to_vec(frame).map_err(failure)?;
        unsafe { crate::runner_ipc::windows_pipe::broker_write_frame(handle, &bytes, Instant::now() + FRAME_TIMEOUT).map_err(failure) }
    }

    fn read_frame(handle: *mut std::ffi::c_void) -> Result<BrokerFrame, String> {
        let bytes = unsafe { crate::runner_ipc::windows_pipe::broker_read_frame(handle, Instant::now() + FRAME_TIMEOUT).map_err(failure)? };
        serde_json::from_slice(&bytes).map_err(failure)
    }

    fn duplicate_handle(raw: *mut std::ffi::c_void) -> Result<Handle, String> {
        use windows_sys::Win32::Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS};
        let mut copy = std::ptr::null_mut();
        if unsafe { DuplicateHandle(GetCurrentProcess(), raw, GetCurrentProcess(), &mut copy, 0, 0, DUPLICATE_SAME_ACCESS) } == 0 {
            return Err(failure(unsafe { GetLastError() }));
        }
        Ok(Handle(copy as usize))
    }

    impl Service {
        fn authenticate(&self, pipe: *mut std::ffi::c_void) -> Result<Peer, String> {
            let owner = self.owner.lock().map_err(failure)?;
            let owner = owner.as_ref().ok_or("native_broker_authority_denied: execution has not started")?;
            if self.stopped.load(Ordering::Acquire) || unsafe { WaitForSingleObject(owner.process.raw(), 0) } != WAIT_TIMEOUT {
                return Err("native_broker_authority_denied: execution owner is no longer live".to_string());
            }
            let mut pid = 0;
            if unsafe { GetNamedPipeClientProcessId(pipe, &mut pid) } == 0 { return Err(failure(unsafe { GetLastError() })); }
            let raw = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_DUP_HANDLE | 0x0010_0000, 0, pid) };
            if raw.is_null() { return Err(failure(unsafe { GetLastError() })); }
            let process = Handle(raw as usize);
            let mut in_job = 0;
            if unsafe { IsProcessInJob(process.raw(), owner.job.raw(), &mut in_job) } == 0 || in_job == 0 {
                return Err("native_broker_authority_denied: caller does not belong to this execution Job".to_string());
            }
            if unsafe { WaitForSingleObject(process.raw(), 0) } != WAIT_TIMEOUT {
                return Err("native_broker_authority_denied: caller exited during authentication".to_string());
            }
            let (token, principal, restricting_sids) = unsafe { crate::agent_subprocess::native_broker_token_snapshot(process.raw())? };
            let token = Handle(token);
            if !principal.eq_ignore_ascii_case(&owner.principal) {
                return Err("native_broker_authority_denied: caller principal changed".to_string());
            }
            Ok(Peer { process, token, principal, restricting_sids })
        }

        fn peer_authority(&self, peer: &Peer) -> Result<BrokerAuthority, String> {
            let owner = self.owner.lock().map_err(failure)?;
            let owner = owner.as_ref().ok_or("native_broker_authority_denied: execution has not started")?;
            let mut actual = peer.restricting_sids.clone();
            let mut original = owner.restricting_sids.clone();
            actual.sort(); original.sort();
            if actual == original { return Ok(self.capabilities.authority.clone()); }
            let issued = self.capabilities.issued.lock().map_err(failure)?;
            let mut readable = Vec::new();
            let mut writable = Vec::new();
            for sid in &actual {
                if let Some(Some(scope)) = issued.get(sid) {
                    readable.extend(scope.readable.iter().cloned());
                    writable.extend(scope.writable.iter().cloned());
                }
            }
            if readable.is_empty() { return Err("native_broker_authority_denied: caller has no bound workspace capability".to_string()); }
            Ok(BrokerAuthority { readable, writable })
        }

        fn handle_request(&self, pipe: *mut std::ffi::c_void, peer: &Peer) -> Result<(), String> {
            let bytes = unsafe { crate::runner_ipc::windows_pipe::broker_read_frame(pipe, Instant::now() + FRAME_TIMEOUT).map_err(failure)? };
            let request: BrokerRequest = serde_json::from_slice(&bytes).map_err(failure)?;
            if self.stopped.load(Ordering::Acquire) || unsafe { WaitForSingleObject(peer.process.raw(), 0) } != WAIT_TIMEOUT {
                return Err("native_broker_authority_denied: execution or caller ended".to_string());
            }
            {
                let owner = self.owner.lock().map_err(failure)?;
                if owner.as_ref().map_or(true, |owner| unsafe { WaitForSingleObject(owner.process.raw(), 0) } != WAIT_TIMEOUT) {
                    return Err("native_broker_authority_denied: execution owner ended".to_string());
                }
            }
            if !crate::runner_ipc::constant_time_equal(request.nonce.as_bytes(), self.nonce.as_bytes()) {
                return Err("native_broker_authority_denied: wrong execution nonce".to_string());
            }
            if uuid::Uuid::parse_str(&request.id).is_err() { return Err("native_broker_authority_denied: invalid request identity".to_string()); }
            let _permission_guard = self.revalidate.as_ref().map(|check| check()).transpose()?;
            let mut used = self.used_requests.lock().map_err(failure)?;
            if used.len() >= 32768 || !used.insert(request.id) { return Err("native_broker_authority_denied: stale or repeated request".to_string()); }
            drop(used);
            let authority = self.peer_authority(peer)?;
            let reply = match request.operation {
                BrokerOperation::IssueSid {} => {
                    let sid = crate::agent_subprocess::generate_worker_workspace_sid().ok_or("native broker workspace profile unavailable")?;
                    self.capabilities.record_issued(sid.clone())?;
                    BrokerFrame::Sid { sid }
                }
                BrokerOperation::BindWorkspace { sid, paths } => {
                    for path in &paths { authority.authorize_path(path, true)?; }
                    self.capabilities.bind(&sid, paths)?;
                    BrokerFrame::Bound {}
                }
                BrokerOperation::AccessCheck { sid, path, desired_access } => {
                    if !crate::sandbox_account::current_process_user_sid().map_err(failure)?.eq_ignore_ascii_case(&peer.principal) {
                        return Err("native_broker_authority_denied: access check requires the caller's principal".to_string());
                    }
                    authority.authorize_path(&path, false)?;
                    if !self.capabilities.issued.lock().map_err(failure)?.get(&sid).is_some_and(Option::is_some) {
                        return Err("native_broker_authority_denied: SID has no workspace binding".to_string());
                    }
                    let (allowed, granted) = crate::agent_subprocess::native_broker_access_check(&sid, &path, desired_access)?;
                    BrokerFrame::Access { allowed, granted }
                }
                BrokerOperation::PublishExecutable { source, destination } => {
                    if !crate::sandbox_account::current_process_user_sid().map_err(failure)?.eq_ignore_ascii_case(&peer.principal) {
                        return Err("native_broker_authority_denied: publication requires the caller's principal".to_string());
                    }
                    authority.authorize_path(&source, false)?;
                    authority.authorize_path(&destination, true)?;
                    if destination.extension().and_then(|value| value.to_str()).map_or(true, |extension| !extension.eq_ignore_ascii_case("exe")) {
                        return Err("native_broker_authority_denied: executable destination must end in .exe".to_string());
                    }
                    if destination.exists() {
                        crate::agent_subprocess::verify_existing_projected_executable(&source, &destination)?;
                    } else {
                        crate::agent_subprocess::project_agent_executable_create_only_on_host(&source, &destination)?;
                    }
                    BrokerFrame::Published {}
                }
                BrokerOperation::DeriveToken { cwd, workspace_sid, source_workspace_sid } => {
                    authority.authorize_path(&cwd, false)?;
                    let token = if let Some(sid) = workspace_sid.as_deref() {
                        authority.authorize_path(&cwd, true)?;
                        self.capabilities.authorize_workspace(sid, &cwd)?;
                        {
                            let issued = self.capabilities.issued.lock().map_err(failure)?;
                            let binding = issued.get(sid).and_then(Option::as_ref).ok_or("native_broker_authority_denied: workspace binding disappeared")?;
                            for root in &binding.writable { authority.authorize_path(&root.path, true)?; }
                        }
                        if let Some(source) = source_workspace_sid.as_deref() {
                            if !peer.restricting_sids.iter().any(|existing| existing.eq_ignore_ascii_case(source)) {
                                let issued = self.capabilities.issued.lock().map_err(failure)?;
                                let binding = issued.get(source).and_then(Option::as_ref).ok_or("native_broker_authority_denied: source SID is outside the caller's authority")?;
                                for root in &binding.readable { authority.authorize_path(&root.path, false)?; }
                                for root in &binding.writable { authority.authorize_path(&root.path, true)?; }
                            }
                        }
                        let host = crate::sandbox_account::current_process_user_sid().map_err(failure)?;
                        if !host.eq_ignore_ascii_case(&peer.principal) {
                            return Err("native_broker_authority_denied: this host cannot change the caller principal".to_string());
                        }
                        Handle(crate::agent_subprocess::native_broker_create_scope_token(sid, source_workspace_sid.as_deref())?)
                    } else {
                        duplicate_handle(peer.token.raw())?
                    };
                    let mut transferred = std::ptr::null_mut();
                    if unsafe { DuplicateHandle(GetCurrentProcess(), token.raw(), peer.process.raw(), &mut transferred, 0, 0, DUPLICATE_SAME_ACCESS) } == 0 {
                        return Err(failure(unsafe { GetLastError() }));
                    }
                    BrokerFrame::Token { handle: transferred as usize as u64 }
                }
            };
            write_frame(pipe, &reply)
        }

        fn serve(self: Arc<Self>, first: crate::runner_ipc::windows_pipe::PipeHandle, owner_sid: String, principal: String) {
            let mut pipe = first;
            while !self.stopped.load(Ordering::Acquire) {
                let connected = unsafe { crate::runner_ipc::windows_pipe::broker_connect(pipe.raw, Instant::now() + Duration::from_millis(250)) };
                if let Err(error) = connected {
                    if matches!(error, crate::runner_ipc::RunnerIpcError::Timeout(_)) { continue; }
                    self.stopped.store(true, Ordering::Release); break;
                }
                let next = match crate::runner_ipc::windows_pipe::create_broker_pipe(&self.endpoint, &owner_sid, &principal, false) {
                    Ok(next) => next,
                    Err(_) => { self.stopped.store(true, Ordering::Release); break; }
                };
                let connected = pipe.raw as usize;
                std::mem::forget(pipe);
                let service = self.clone();
                std::thread::spawn(move || {
                    let pipe = Handle(connected);
                    let result = service.authenticate(pipe.raw()).and_then(|peer| service.handle_request(pipe.raw(), &peer));
                    if let Err(error) = result { let _ = write_frame(pipe.raw(), &BrokerFrame::Error { error }); }
                });
                pipe = next;
            }
        }
    }

    #[cfg(test)]
    pub(super) fn with_authority<T>(authority: BrokerAuthority, scratch: Option<PathBuf>, root_workspace_sid: Option<&str>, data_root: Option<&Path>, revalidate: Option<crate::agent_subprocess::PreResumeAuthorityCheck>, operation: impl FnOnce() -> Result<T, crate::agent_subprocess::AgentSubprocessError>) -> Result<T, crate::agent_subprocess::AgentSubprocessError> {
        if client_config()?.is_some() { return operation(); }
        let temporary = if scratch.is_none() { Some(tempfile::Builder::new().prefix("cdw-native-").tempdir().map_err(|error| crate::agent_subprocess::AgentSubprocessError::Runtime(failure(error)))?) } else { None };
        let temporary_path = scratch.unwrap_or_else(|| temporary.as_ref().unwrap().path().to_path_buf());
        if let Some(sid) = root_workspace_sid {
            let target = temporary_path.to_string_lossy().to_string();
            let data_root = data_root.ok_or_else(|| crate::agent_subprocess::AgentSubprocessError::Runtime("native broker app-data authority unavailable".to_string()))?;
            let permission = crate::workspace_assignment::WorkspaceGrantAuthorization::for_owned_or_disposable_state(data_root, "native-broker", &[target.clone()]).map_err(crate::agent_subprocess::AgentSubprocessError::Runtime)?;
            let report = crate::agent_subprocess::apply_worker_workspace_grants_checked(sid, &[target], &permission).map_err(crate::agent_subprocess::AgentSubprocessError::Runtime)?;
            if !report.failures.is_empty() {
                return Err(crate::agent_subprocess::AgentSubprocessError::Runtime(report.failures.into_iter().map(|failure| format!("{}: {}", failure.path, failure.detail)).collect::<Vec<_>>().join("; ")));
            }
        }
        let mut authority = authority;
        let root = ScopeRoot { identity: directory_identity(&temporary_path).map_err(crate::agent_subprocess::AgentSubprocessError::Runtime)?, path: temporary_path.clone() };
        authority.readable.push(root.clone()); authority.writable.push(root);
        let pending = Arc::new(Pending { authority, _temporary: temporary, temporary_path, revalidate, root_workspace_sid: root_workspace_sid.map(str::to_string), service: Mutex::new(None) });
        let old = PENDING.with(|slot| slot.replace(Some(pending.clone())));
        struct Restore(Option<Arc<Pending>>, Arc<Pending>);
        impl Drop for Restore { fn drop(&mut self) { if let Ok(service) = self.1.service.lock() { if let Some(service) = service.as_ref() { service.stopped.store(true, Ordering::Release); } } PENDING.with(|slot| slot.replace(self.0.take())); } }
        let _restore = Restore(old, pending);
        operation()
    }

    pub(super) fn prepare_root_environment(envs: &mut Vec<(String, String)>, principal: &str) -> Result<(), String> {
        let pending = PENDING.with(|slot| slot.borrow().clone());
        let Some(pending) = pending else { return Ok(()); };
        let owner_sid = crate::sandbox_account::current_process_user_sid().map_err(failure)?;
        let mut random = [0u8; 64];
        if unsafe { windows_sys::Win32::Security::Cryptography::BCryptGenRandom(std::ptr::null_mut(), random.as_mut_ptr(), random.len() as u32, windows_sys::Win32::Security::Cryptography::BCRYPT_USE_SYSTEM_PREFERRED_RNG) } != 0 {
            return Err("native broker nonce generation failed".to_string());
        }
        let (endpoint, nonce) = crate::runner_ipc::generate_rendezvous_identity(&random).map_err(failure)?;
        let pipe = crate::runner_ipc::windows_pipe::create_broker_pipe(&endpoint, &owner_sid, principal, true).map_err(failure)?;
        let service = Arc::new(Service { endpoint: endpoint.clone(), nonce: crate::runner_ipc::nonce_to_hex(&nonce), capabilities: WorkspaceCapabilities::new(pending.authority.clone()), owner: Mutex::new(None), stopped: AtomicBool::new(false), used_requests: Mutex::new(BTreeSet::new()), revalidate: pending.revalidate.clone() });
        if let Some(sid) = pending.root_workspace_sid.as_deref() {
            service.capabilities.record_issued(sid.to_string())?;
            service.capabilities.bind(sid, pending.authority.writable.iter().map(|root| root.path.clone()).collect())?;
        }
        *pending.service.lock().map_err(failure)? = Some(service.clone());
        for key in [ENDPOINT, NONCE, OWNER, "TEMP", "TMP"] { envs.retain(|(existing, _)| !existing.eq_ignore_ascii_case(key)); }
        envs.extend([(ENDPOINT.to_string(), endpoint), (NONCE.to_string(), service.nonce.clone()), (OWNER.to_string(), unsafe { GetCurrentProcessId() }.to_string()), ("TEMP".to_string(), pending.temporary_path.to_string_lossy().to_string()), ("TMP".to_string(), pending.temporary_path.to_string_lossy().to_string())]);
        let raw = pipe.raw as usize;
        std::mem::forget(pipe);
        let principal = principal.to_string();
        std::thread::spawn(move || service.serve(crate::runner_ipc::windows_pipe::PipeHandle { raw: raw as *mut _ }, owner_sid, principal));
        Ok(())
    }

    pub(super) unsafe fn register_root(process: *mut std::ffi::c_void, job: *mut std::ffi::c_void) -> Result<(), String> {
        let service = PENDING.with(|slot| slot.borrow().as_ref().and_then(|pending| pending.service.lock().ok().and_then(|service| service.clone())));
        let Some(service) = service else { return Ok(()); };
        let mut owner = service.owner.lock().map_err(failure)?;
        if let Some(existing) = owner.as_ref() {
            if windows_sys::Win32::System::Threading::GetProcessId(existing.process.raw()) == windows_sys::Win32::System::Threading::GetProcessId(process) {
                return Ok(());
            }
            return Err("native_broker_authority_denied: execution owner changed".to_string());
        }
        let (token, principal, restricting_sids) = crate::agent_subprocess::native_broker_token_snapshot(process)?;
        drop(Handle(token));
        *owner = Some(RootOwner { process: duplicate_handle(process)?, job: duplicate_handle(job)?, principal, restricting_sids });
        Ok(())
    }

    struct ClientConfig { endpoint: String, nonce: String, owner: u32 }
    fn client_config() -> Result<Option<ClientConfig>, crate::agent_subprocess::AgentSubprocessError> {
        let endpoint = std::env::var(ENDPOINT).ok(); let nonce = std::env::var(NONCE).ok(); let owner = std::env::var(OWNER).ok();
        if endpoint.is_none() && nonce.is_none() && owner.is_none() { return Ok(None); }
        let error = || crate::agent_subprocess::AgentSubprocessError::Runtime("native_broker_authority_denied: incomplete broker context".to_string());
        let endpoint = endpoint.ok_or_else(error)?;
        if !crate::runner_ipc::is_valid_local_endpoint(&endpoint) { return Err(error()); }
        Ok(Some(ClientConfig { endpoint, nonce: nonce.ok_or_else(error)?, owner: owner.ok_or_else(error)?.parse().map_err(|_| error())? }))
    }

    fn connect_client(config: &ClientConfig) -> Result<Handle, String> {
        let wide = config.endpoint.encode_utf16().chain(std::iter::once(0)).collect::<Vec<_>>();
        let deadline = Instant::now() + FRAME_TIMEOUT;
        loop {
            let raw = unsafe { CreateFileW(wide.as_ptr(), 0x80000000 | 0x40000000, 0, std::ptr::null(), OPEN_EXISTING, FILE_FLAG_OVERLAPPED, std::ptr::null_mut()) };
            if raw != INVALID_HANDLE_VALUE {
                let handle = Handle(raw as usize);
                let mut owner = 0;
                if unsafe { GetNamedPipeServerProcessId(handle.raw(), &mut owner) } == 0 || owner != config.owner {
                    return Err("native_broker_authority_denied: wrong host process".to_string());
                }
                return Ok(handle);
            }
            if Instant::now() >= deadline { return Err("native broker connection deadline exceeded".to_string()); }
            unsafe { WaitNamedPipeW(wide.as_ptr(), 100); }
        }
    }

    pub(super) fn simple_request(operation: BrokerOperation) -> Result<Option<BrokerFrame>, String> {
        let config = client_config().map_err(failure)?;
        let Some(config) = config else { return Ok(None); };
        let handle = connect_client(&config)?;
        let request = BrokerRequest { nonce: config.nonce, id: uuid::Uuid::new_v4().to_string(), operation };
        let bytes = serde_json::to_vec(&request).map_err(failure)?;
        unsafe { crate::runner_ipc::windows_pipe::broker_write_frame(handle.raw(), &bytes, Instant::now() + FRAME_TIMEOUT).map_err(failure)?; }
        match read_frame(handle.raw())? { BrokerFrame::Error { error } => Err(error), response => Ok(Some(response)) }
    }

    pub(super) fn inherit_client_environment(envs: &mut Vec<(String, String)>) -> Result<(), String> {
        let Some(config) = client_config().map_err(failure)? else { return Ok(()); };
        for key in [ENDPOINT, NONCE, OWNER] { envs.retain(|(existing, _)| !existing.eq_ignore_ascii_case(key)); }
        envs.extend([(ENDPOINT.to_string(), config.endpoint), (NONCE.to_string(), config.nonce), (OWNER.to_string(), config.owner.to_string())]);
        Ok(())
    }

}

#[cfg(all(windows, test))]
pub(crate) fn with_launch_authority<T>(authority: BrokerAuthority, operation: impl FnOnce() -> Result<T, crate::agent_subprocess::AgentSubprocessError>) -> Result<T, crate::agent_subprocess::AgentSubprocessError> {
    windows::with_authority(authority, None, None, None, None, operation)
}

#[cfg(windows)]
pub(crate) fn prepare_root_environment(envs: &mut Vec<(String, String)>, principal: &str) -> Result<(), String> { windows::prepare_root_environment(envs, principal) }

#[cfg(windows)]
pub(crate) unsafe fn register_root(process: *mut std::ffi::c_void, job: *mut std::ffi::c_void) -> Result<(), String> { windows::register_root(process, job) }

#[cfg(windows)]
pub(crate) fn issue_sid_if_client() -> Result<Option<String>, String> {
    match windows::simple_request(BrokerOperation::IssueSid {})? {
        None => Ok(None),
        Some(BrokerFrame::Sid { sid }) => Ok(Some(sid)),
        _ => Err("native broker returned an invalid SID response".to_string()),
    }
}

#[cfg(windows)]
pub(crate) fn bind_successful_grants(sid: &str, report: &crate::agent_subprocess::WorkspaceGrantReport) -> Result<(), String> {
    let paths = report.applied.iter().map(|outcome| PathBuf::from(&outcome.path)).filter(|path| path.is_dir()).collect::<Vec<_>>();
    if paths.is_empty() { return Ok(()); }
    match windows::simple_request(BrokerOperation::BindWorkspace { sid: sid.to_string(), paths })? {
        None | Some(BrokerFrame::Bound {}) => Ok(()),
        _ => Err("native broker returned an invalid workspace binding response".to_string()),
    }
}

#[cfg(all(windows, test))]
pub(crate) fn access_check_if_client(sid: &str, path: &Path, desired_access: u32) -> Result<Option<(bool, u32)>, String> {
    match windows::simple_request(BrokerOperation::AccessCheck { sid: sid.to_string(), path: path.to_path_buf(), desired_access })? {
        None => Ok(None),
        Some(BrokerFrame::Access { allowed, granted }) => Ok(Some((allowed, granted))),
        _ => Err("native broker returned an invalid access-check response".to_string()),
    }
}

#[cfg(all(windows, test))]
pub(crate) fn publish_if_client(source: &Path, destination: &Path) -> Result<bool, String> {
    match windows::simple_request(BrokerOperation::PublishExecutable { source: source.to_path_buf(), destination: destination.to_path_buf() })? {
        None => Ok(false),
        Some(BrokerFrame::Published {}) => Ok(true),
        _ => Err("native broker returned an invalid publication response".to_string()),
    }
}

#[cfg(windows)]
pub(crate) fn token_if_client(cwd: &Path, workspace_sid: Option<&str>, source_workspace_sid: Option<&str>) -> Result<Option<usize>, String> {
    match windows::simple_request(BrokerOperation::DeriveToken { cwd: cwd.to_path_buf(), workspace_sid: workspace_sid.map(str::to_string), source_workspace_sid: source_workspace_sid.map(str::to_string) })? {
        None => Ok(None),
        Some(BrokerFrame::Token { handle }) if handle != 0 => Ok(Some(usize::try_from(handle).map_err(|_| "native broker token handle overflow")?)),
        _ => Err("native broker returned an invalid restricted-token response".to_string()),
    }
}

#[cfg(windows)]
pub(crate) fn inherit_client_environment(envs: &mut Vec<(String, String)>) -> Result<(), String> { windows::inherit_client_environment(envs) }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn authority_allows_its_workspace_and_refuses_other_roots() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        let other = temp.path().join("workspace-other");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let authority = BrokerAuthority::new(vec![workspace.clone()], vec![workspace.clone()]).unwrap();
        assert!(authority.authorize_path(&workspace.join("artifact.exe"), true).is_ok());
        assert!(authority.authorize_path(&other.join("artifact.exe"), true).is_err());
        assert!(authority.authorize_path(&workspace.join("../workspace-other/artifact.exe"), true).is_err());
    }

    #[test]
    fn read_only_authority_cannot_publish_or_grant_write_access() {
        let temp = tempfile::tempdir().unwrap();
        let authority = BrokerAuthority::new(vec![temp.path().to_path_buf()], Vec::new()).unwrap();
        assert!(authority.authorize_path(&temp.path().join("source.exe"), false).is_ok());
        assert!(authority.authorize_path(&temp.path().join("source.exe"), true).is_err());
    }

    #[test]
    fn replacement_of_an_authorized_directory_revokes_broker_access() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("workspace");
        std::fs::create_dir_all(&root).unwrap();
        let authority = BrokerAuthority::new(vec![root.clone()], vec![root.clone()]).unwrap();
        std::fs::rename(&root, temp.path().join("old-workspace")).unwrap();
        std::fs::create_dir_all(&root).unwrap();
        assert!(authority.authorize_path(&root.join("artifact.exe"), true).is_err());
    }

    #[test]
    fn request_schema_has_no_arbitrary_host_command_or_account_selection() {
        for input in [
            r#"{"nonce":"x","id":"1","operation":{"kind":"run_unrestricted","command":"anything"}}"#,
            r#"{"nonce":"x","id":"1","operation":{"kind":"issue_sid","account":"Administrator"}}"#,
            r#"{"nonce":"x","id":"1","operation":{"kind":"issue_sid"},"claimed_pid":1}"#,
        ] {
            assert!(serde_json::from_str::<BrokerRequest>(input).is_err(), "{input}");
        }
    }

    #[test]
    fn a_sid_must_be_issued_and_bound_before_it_can_authorize_a_launch() {
        let temp = tempfile::tempdir().unwrap();
        let authority = BrokerAuthority::new(vec![temp.path().to_path_buf()], vec![temp.path().to_path_buf()]).unwrap();
        let capabilities = WorkspaceCapabilities::new(authority);
        assert!(capabilities.bind("caller-invented", vec![temp.path().to_path_buf()]).is_err());
        capabilities.record_issued("host-issued".to_string()).unwrap();
        assert!(capabilities.authorize_workspace("host-issued", temp.path()).is_err());
        capabilities.bind("host-issued", vec![temp.path().to_path_buf()]).unwrap();
        capabilities.bind("host-issued", vec![temp.path().to_path_buf()]).unwrap();
        assert!(capabilities.authorize_workspace("host-issued", temp.path()).is_ok());
    }

    #[test]
    fn a_workspace_capability_cannot_be_rebound_to_a_sibling_or_an_outside_root() {
        let temp = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let child = temp.path().join("child");
        let sibling = temp.path().join("sibling");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::create_dir_all(&sibling).unwrap();
        let capabilities = WorkspaceCapabilities::new(BrokerAuthority::new(vec![temp.path().to_path_buf()], vec![temp.path().to_path_buf()]).unwrap());
        capabilities.record_issued("child".to_string()).unwrap();
        assert!(capabilities.bind("child", vec![other.path().to_path_buf()]).is_err());
        capabilities.bind("child", vec![child.clone()]).unwrap();
        assert!(capabilities.authorize_workspace("child", &child).is_ok());
        assert!(capabilities.authorize_workspace("child", &sibling).is_err());
        assert!(capabilities.bind("child", vec![sibling]).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn verified_incremental_grants_are_atomic_and_expired_facades_never_resurrect() {
        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("workspace");
        let granted = temp.path().join("owned-state");
        let refused = temp.path().join("ungranted-state");
        let facade = temp.path().join("worker-runtime").join("execution-owner-0123456789abcdef0123456789abcdef");
        for path in [&workspace, &granted, &refused, &facade] {
            std::fs::create_dir_all(path).unwrap();
        }
        let sid = crate::agent_subprocess::generate_worker_workspace_sid().unwrap();
        let authority = crate::workspace_assignment::WorkspaceGrantAuthorization::for_owned_or_disposable_state(
            temp.path(), "native-broker-test",
            &[granted.to_string_lossy().to_string(), facade.to_string_lossy().to_string()],
        ).unwrap();
        let report = crate::agent_subprocess::apply_worker_workspace_grants_checked(
            &sid,
            &[granted.to_string_lossy().to_string(), facade.to_string_lossy().to_string()],
            &authority,
        ).unwrap();
        assert!(report.failures.is_empty(), "{report:?}");

        let capabilities = WorkspaceCapabilities::new(BrokerAuthority::new(
            vec![temp.path().to_path_buf()], vec![temp.path().to_path_buf()],
        ).unwrap());
        capabilities.record_issued(sid.clone()).unwrap();
        capabilities.bind(&sid, vec![workspace.clone()]).unwrap();
        assert!(capabilities.bind(&sid, vec![granted.clone(), refused.clone()]).is_err());
        assert!(capabilities.authorize_workspace(&sid, &granted).is_err(), "partial binding must not survive a denied request");
        capabilities.bind(&sid, vec![granted.clone(), facade.clone()]).unwrap();
        assert!(capabilities.authorize_workspace(&sid, &granted).is_ok());
        assert!(capabilities.authorize_workspace(&sid, &refused).is_err());

        std::fs::remove_dir(&facade).unwrap();
        capabilities.bind(&sid, vec![granted.clone()]).unwrap();
        std::fs::create_dir_all(&facade).unwrap();
        assert!(capabilities.authorize_workspace(&sid, &facade).is_err(), "recreated facade cannot inherit the expired SID capability");
    }

    #[cfg(windows)]
    #[test]
    fn host_launch_does_not_activate_a_scoped_broker() {
        let root = tempfile::tempdir().unwrap();
        let executable = std::env::current_exe().unwrap();
        let authority = BrokerAuthority::new(vec![root.path().to_path_buf()], vec![root.path().to_path_buf()]).unwrap();
        let result = with_launch_authority(authority, || {
            crate::agent_subprocess::spawn_agent_program_blocking_with_sink_identity_and_lifecycle(
                executable,
                vec!["--exact".into(), "agent_subprocess::tests::windows_execution_security_probe".into(), "--ignored".into(), "--nocapture".into()],
                root.path().to_path_buf(), Vec::new(), Box::new(std::io::empty()),
                Some(std::time::Duration::from_secs(20)), None, None, None, None,
            )
        }).unwrap();
        assert_eq!(result.exit_code, Some(0), "{result:?}");
        assert!(result.stdout.contains("\"restricted\":false"), "{result:?}");
        assert!(result.stdout.contains("\"nativeBrokerConfigured\":false"), "{result:?}");
    }
}
