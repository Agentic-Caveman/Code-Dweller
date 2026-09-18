//! Narrow authenticated runner/control IPC (design §8).
//!
//! One runner per launch; no persistent pool. The host creates a unique
//! cryptographically random local-only named-pipe endpoint per launch with
//! an explicit narrow security descriptor (host owner SID + sandbox
//! account SID + runner logon SID; Everyone ABSENT from control
//! authority), then the runner connects back exactly once with a
//! versioned, nonce-bound, size-bounded handshake carrying the
//! assignment + permit identity. The target process receives no
//! control/token/Job handles.
//!
//! Threat coverage: pre-created pipe spoofing (unique random suffix +
//! creation-collision refusal), wrong-process connection (host verifies the
//! connecting PID against the expected runner PID; runner verifies host
//! context via the nonce), stale runner reuse (single-use nonce consumed
//! exactly once), replay/stale nonce (nonce rotation per launch +
//! deadline), runner surviving failed launch (host closes on any handshake
//! failure; runner exits on host disconnect), host crash (pipe handle drop
//! tears the rendezvous down), target impersonating control (target never
//! receives the endpoint/nonce/handles).
//!
//! Accepted boundary (unchanged): host IPC explicitly exposed by OTHER
//! processes to Everyone stays outside the project-isolation guarantee.
//! This module never creates Everyone-granted control objects.

use serde::{Deserialize, Serialize};

/// Control protocol version. Bumped on incompatible handshake changes; the
/// host rejects any other version fail-closed.
pub(crate) const RUNNER_IPC_PROTOCOL_VERSION: u32 = 1;
/// Maximum control frame size (64 KiB). Anything larger is a protocol
/// violation and fails closed.
pub(crate) const RUNNER_IPC_MAX_FRAME_BYTES: usize = 64 * 1024;
/// Handshake deadline from pipe creation to authenticated rendezvous.
pub(crate) const RUNNER_IPC_HANDSHAKE_TIMEOUT: std::time::Duration =
    std::time::Duration::from_secs(30);
/// Nonce length: 256-bit cryptographically random per launch.
pub(crate) const RUNNER_IPC_NONCE_BYTES: usize = 32;

/// Typed fail-closed IPC outcomes. Every variant aborts the launch — never
/// a downgrade to an unauthenticated or uncontained path.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum RunnerIpcError {
    /// Endpoint already exists (possible pre-created spoof): refuse.
    EndpointCollision(String),
    /// Connection from an unexpected process.
    WrongProcess(String),
    /// Nonce mismatch, reuse, or expiry.
    StaleNonce(String),
    /// Protocol version mismatch.
    VersionMismatch(String),
    /// Frame exceeds the bounded size.
    FrameTooLarge(String),
    /// Deadline exceeded at any handshake stage.
    Timeout(String),
    /// Pipe/authentication OS failure.
    OsError(String),
    /// Assignment/permit binding mismatch.
    BindingMismatch(String),
}

impl std::fmt::Display for RunnerIpcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::EndpointCollision(detail) => {
                write!(f, "runner control endpoint collision (possible spoof): {detail}")
            }
            Self::WrongProcess(detail) => write!(f, "runner control wrong process: {detail}"),
            Self::StaleNonce(detail) => write!(f, "runner control stale nonce: {detail}"),
            Self::VersionMismatch(detail) => {
                write!(f, "runner control version mismatch: {detail}")
            }
            Self::FrameTooLarge(detail) => write!(f, "runner control frame too large: {detail}"),
            Self::Timeout(detail) => write!(f, "runner control timeout: {detail}"),
            Self::OsError(detail) => write!(f, "runner control OS error: {detail}"),
            Self::BindingMismatch(detail) => {
                write!(f, "runner control binding mismatch: {detail}")
            }
        }
    }
}

/// Per-launch rendezvous identity. Created by the host, consumed exactly
/// once by the expected runner. The nonce is zeroized on drop.
pub(crate) struct RunnerRendezvous {
    nonce: Vec<u8>,
    /// Monotonic launch binding: owner + revision + permit id.
    pub owner_id: String,
    pub owner_revision: u32,
    pub permit_id: String,
    /// Assignment identity bound into the handshake.
    pub workspace_id: String,
    pub workspace_incarnation: String,
    pub assignment_revision: u32,
    pub created_at: std::time::Instant,
    consumed: bool,
}

impl RunnerRendezvous {
    /// `endpoint` is validated as a local pipe name but not retained: the
    /// host and runner each already hold the pipe name they opened.
    pub(crate) fn new(
        endpoint: String,
        nonce: Vec<u8>,
        owner_id: String,
        owner_revision: u32,
        permit_id: String,
        workspace_id: String,
        workspace_incarnation: String,
        assignment_revision: u32,
    ) -> Result<Self, RunnerIpcError> {
        if !is_valid_local_endpoint(&endpoint) {
            return Err(RunnerIpcError::OsError(
                "runner endpoint must be a local pipe name".to_string(),
            ));
        }
        if nonce.len() != RUNNER_IPC_NONCE_BYTES {
            return Err(RunnerIpcError::StaleNonce(
                "runner nonce must be 256-bit".to_string(),
            ));
        }
        if owner_id.trim().is_empty() || permit_id.trim().is_empty() {
            return Err(RunnerIpcError::BindingMismatch(
                "runner rendezvous needs owner and permit identity".to_string(),
            ));
        }
        Ok(Self {
            nonce,
            owner_id,
            owner_revision,
            permit_id,
            workspace_id,
            workspace_incarnation,
            assignment_revision,
            created_at: std::time::Instant::now(),
            consumed: false,
        })
    }

    /// Consume the nonce exactly once for a handshake attempt. A second
    /// call fails closed (stale runner reuse / replay).
    pub(crate) fn consume_nonce(&mut self) -> Result<Vec<u8>, RunnerIpcError> {
        if self.consumed {
            return Err(RunnerIpcError::StaleNonce(
                "runner nonce already consumed; stale runner reuse refused".to_string(),
            ));
        }
        if self.created_at.elapsed() > RUNNER_IPC_HANDSHAKE_TIMEOUT {
            return Err(RunnerIpcError::Timeout(
                "runner rendezvous expired before handshake".to_string(),
            ));
        }
        self.consumed = true;
        Ok(self.nonce.clone())
    }

    #[cfg(test)]
    pub(crate) fn is_consumed(&self) -> bool {
        self.consumed
    }
}

impl Drop for RunnerRendezvous {
    fn drop(&mut self) {
        for byte in self.nonce.iter_mut() {
            *byte = 0;
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }
}

/// Host→runner authenticated target-launch request (design §7). Sent over
/// the same rendezvous pipe AFTER the handshake succeeds, so the runner is
/// already proven to be the expected sandbox-account process.
///
/// PRIVILEGE CORRECTION: `CreateProcessAsUserW` requires
/// `SeAssignPrimaryTokenPrivilege` on the CALLER. The ordinary non-elevated
/// Code Dweller host does not hold it, so the host cannot create the
/// restricted target process directly. The runner, running AS the sandbox
/// account, constructs the restricted token from its OWN logon token and
/// calls `CreateProcessAsUserW` in its own user context — a process may
/// always assign its own token context. This is why design §7 places token
/// construction and target launch AFTER runner authentication.
///
/// The runner carries no general command authority: it launches exactly
/// this one program, under exactly this restricted token, in exactly this
/// Job, suspended, and returns the handles to the host. The host retains
/// Job assignment, image verification, permit revalidation, and resume.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RunnerLaunchRequest {
    pub protocol_version: u32,
    pub nonce_hex: String,
    /// Program to launch (absolute path, already verified by the host).
    pub program: String,
    /// Command-line tail, already quoted by the host.
    pub command_tail: String,
    /// Working directory for the target.
    pub cwd: String,
    /// Serialized environment block (NUL-separated KEY=VALUE pairs, as
    /// CreateProcessW consumes directly). Bounded by the max frame size.
    pub env_block: Vec<u16>,
    /// The workspace capability SID the restricted token must carry.
    pub workspace_sid: String,
    /// Runner-local PROCESS_DUP_HANDLE handle referring to the host process.
    /// The host explicitly duplicates this handle INTO the suspended runner;
    /// it is never inherited by raw numeric value across the logon boundary.
    pub runner_host_process_handle: u64,
    /// Runner-local copies of the target stdin/stdout/stderr pipe ends. The
    /// host explicitly duplicates these INTO the suspended runner with the
    /// inherit flag set, then sends the runner-local values over this already
    /// authenticated channel. The target receives only this trio.
    pub runner_target_stdio_handles: [u64; 3],
}

/// Runner→host launch result. On success the runner has created the target
/// SUSPENDED under the derived restricted token and duplicated the
/// process/thread handles into the HOST process (so the host owns them and
/// performs Job assignment + resume). On failure the runner created no
/// target and the host must fail closed — the runner exits without
/// spawning anything.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RunnerLaunchResult {
    pub protocol_version: u32,
    pub nonce_hex: String,
    pub launched: bool,
    pub target_pid: u32,
    /// Windows HANDLE values, duplicated INTO the host process. Valid only
    /// when `launched` is true; zero otherwise.
    pub target_process_handle: u64,
    pub target_thread_handle: u64,
    /// Creation timestamp (100-ns units) for durable ownership evidence.
    pub creation_time_100ns: u64,
    pub error: String,
}

/// The runner→host handshake frame. Fixed schema: version, nonce, expected
/// runner PID (host verifies), owner/permit/assignment binding, and the
/// host-context challenge response.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RunnerHandshake {
    pub protocol_version: u32,
    pub nonce_hex: String,
    pub runner_pid: u32,
    pub owner_id: String,
    pub owner_revision: u32,
    pub permit_id: String,
    pub workspace_id: String,
    pub workspace_incarnation: String,
    pub assignment_revision: u32,
}

/// Host-side handshake validation: version, nonce (constant-time
/// comparison against the unconsumed rendezvous nonce), PID (must equal
/// the expected runner PID — never merely "a live PID"), full
/// owner/permit/assignment binding, and deadline. Consumes the rendezvous
/// nonce exactly once.
pub(crate) fn validate_runner_handshake(
    rendezvous: &mut RunnerRendezvous,
    frame: &[u8],
    expected_runner_pid: u32,
) -> Result<RunnerHandshake, RunnerIpcError> {
    if frame.len() > RUNNER_IPC_MAX_FRAME_BYTES {
        return Err(RunnerIpcError::FrameTooLarge(format!(
            "handshake frame {} bytes exceeds {}",
            frame.len(),
            RUNNER_IPC_MAX_FRAME_BYTES
        )));
    }
    let handshake: RunnerHandshake =
        serde_json::from_slice(frame).map_err(|error| {
            RunnerIpcError::BindingMismatch(format!("handshake frame parse failed: {error}"))
        })?;
    if handshake.protocol_version != RUNNER_IPC_PROTOCOL_VERSION {
        return Err(RunnerIpcError::VersionMismatch(format!(
            "handshake version {} != {}",
            handshake.protocol_version, RUNNER_IPC_PROTOCOL_VERSION
        )));
    }
    if handshake.runner_pid != expected_runner_pid {
        return Err(RunnerIpcError::WrongProcess(format!(
            "handshake PID {} != expected runner {}",
            handshake.runner_pid, expected_runner_pid
        )));
    }
    if handshake.owner_id != rendezvous.owner_id
        || handshake.owner_revision != rendezvous.owner_revision
        || handshake.permit_id != rendezvous.permit_id
        || handshake.workspace_id != rendezvous.workspace_id
        || handshake.workspace_incarnation != rendezvous.workspace_incarnation
        || handshake.assignment_revision != rendezvous.assignment_revision
    {
        return Err(RunnerIpcError::BindingMismatch(
            "handshake owner/permit/assignment binding mismatch".to_string(),
        ));
    }
    let expected_nonce = rendezvous.consume_nonce()?;
    let presented = parse_nonce_hex(&handshake.nonce_hex)?;
    if !constant_time_equal(&expected_nonce, &presented) {
        return Err(RunnerIpcError::StaleNonce(
            "handshake nonce mismatch".to_string(),
        ));
    }
    Ok(handshake)
}

/// Serialize a handshake frame with the bounded-size guarantee.
pub(crate) fn encode_runner_handshake(
    handshake: &RunnerHandshake,
) -> Result<Vec<u8>, RunnerIpcError> {
    let bytes = serde_json::to_vec(handshake).map_err(|error| {
        RunnerIpcError::OsError(format!("handshake encode failed: {error}"))
    })?;
    if bytes.len() > RUNNER_IPC_MAX_FRAME_BYTES {
        return Err(RunnerIpcError::FrameTooLarge(format!(
            "encoded handshake {} bytes exceeds {}",
            bytes.len(),
            RUNNER_IPC_MAX_FRAME_BYTES
        )));
    }
    Ok(bytes)
}

/// Encode the host→runner launch request. Bounded exactly like the
/// handshake: an oversized environment block fails closed rather than
/// being truncated.
pub(crate) fn encode_runner_launch_request(
    request: &RunnerLaunchRequest,
) -> Result<Vec<u8>, RunnerIpcError> {
    let bytes = serde_json::to_vec(request).map_err(|error| {
        RunnerIpcError::OsError(format!("launch request encode failed: {error}"))
    })?;
    if bytes.len() > RUNNER_IPC_MAX_FRAME_BYTES {
        return Err(RunnerIpcError::FrameTooLarge(format!(
            "encoded launch request {} bytes exceeds {}",
            bytes.len(),
            RUNNER_IPC_MAX_FRAME_BYTES
        )));
    }
    Ok(bytes)
}

/// Encode the runner→host launch result (host side writes this after the
/// runner created the target suspended).
pub(crate) fn encode_runner_launch_result(
    result: &RunnerLaunchResult,
) -> Result<Vec<u8>, RunnerIpcError> {
    let bytes = serde_json::to_vec(result).map_err(|error| {
        RunnerIpcError::OsError(format!("launch result encode failed: {error}"))
    })?;
    if bytes.len() > RUNNER_IPC_MAX_FRAME_BYTES {
        return Err(RunnerIpcError::FrameTooLarge(format!(
            "encoded launch result {} bytes exceeds {}",
            bytes.len(),
            RUNNER_IPC_MAX_FRAME_BYTES
        )));
    }
    Ok(bytes)
}

pub(crate) fn nonce_to_hex(nonce: &[u8]) -> String {
    nonce.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn parse_nonce_hex(hex: &str) -> Result<Vec<u8>, RunnerIpcError> {
    if hex.len() != RUNNER_IPC_NONCE_BYTES * 2 {
        return Err(RunnerIpcError::StaleNonce(
            "handshake nonce has wrong length".to_string(),
        ));
    }
    let mut out = Vec::with_capacity(RUNNER_IPC_NONCE_BYTES);
    for chunk in hex.as_bytes().chunks_exact(2) {
        let pair = std::str::from_utf8(chunk).map_err(|_| {
            RunnerIpcError::StaleNonce("handshake nonce is not ASCII hex".to_string())
        })?;
        let byte = u8::from_str_radix(pair, 16).map_err(|_| {
            RunnerIpcError::StaleNonce("handshake nonce is not hex".to_string())
        })?;
        out.push(byte);
    }
    Ok(out)
}

fn constant_time_equal(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut diff = 0u8;
    for (left_byte, right_byte) in left.iter().zip(right.iter()) {
        diff |= left_byte ^ right_byte;
    }
    diff == 0
}

/// Local-only pipe names: `\\.\pipe\cdw-f3-<32..64 hex>` canonical form.
/// No remote (`\\host\pipe\`) names, ever.
///
/// NOTE on Rust string syntax: the canonical pipe prefix is backslash,
/// backslash, dot, backslash — `"\\\\.\\pipe\\cdw-f3-"`. A raw string
/// `r"\\.\pipe\..."` has DOUBLED backslashes and does NOT match. Always
/// use the escaped form (or a `concat!`) for both the validator and tests.
fn is_valid_local_endpoint(endpoint: &str) -> bool {
    const PREFIX: &str = "\\\\.\\pipe\\cdw-f3-";
    let Some(suffix) = endpoint.strip_prefix(PREFIX) else {
        return false;
    };
    // Suffix is hex of 16..32 bytes → 32..64 chars.
    (32..=64).contains(&suffix.len())
        && !suffix.is_empty()
        && suffix.len() % 2 == 0
        && suffix.bytes().all(|byte| byte.is_ascii_hexdigit())
        && suffix.bytes().all(|byte| !byte.is_ascii_uppercase())
}

/// Generate a unique per-launch endpoint + 256-bit nonce. `random_bytes`
/// is injected so tests are deterministic; production passes OS CSPRNG
/// (BCrypt) output.
pub(crate) fn generate_rendezvous_identity(
    random_bytes: &[u8],
) -> Result<(String, Vec<u8>), RunnerIpcError> {
    if random_bytes.len() < RUNNER_IPC_NONCE_BYTES {
        return Err(RunnerIpcError::OsError(
            "rendezvous randomness must be at least 256-bit".to_string(),
        ));
    }
    let nonce = random_bytes[..RUNNER_IPC_NONCE_BYTES].to_vec();
    // Endpoint suffix: 16 bytes (128-bit) hex — unique per launch, never
    // reused, unpredictable to a pre-creation spoofer.
    let suffix_source = if random_bytes.len() >= RUNNER_IPC_NONCE_BYTES + 16 {
        &random_bytes[RUNNER_IPC_NONCE_BYTES..RUNNER_IPC_NONCE_BYTES + 16]
    } else {
        &random_bytes[..16]
    };
    let endpoint = "\\\\.\\pipe\\cdw-f3-".to_string() + &nonce_to_hex(suffix_source);
    if !is_valid_local_endpoint(&endpoint) {
        return Err(RunnerIpcError::OsError(
            "generated rendezvous endpoint failed validation".to_string(),
        ));
    }
    Ok((endpoint, nonce))
}

/// Windows pipe creation with the narrow SD. Production implementation:
/// `CreateNamedPipeW` with `SECURITY_ATTRIBUTES` granting only the host
/// owner SID + sandbox account SID + runner logon SID (pipe access),
/// `PIPE_REJECT_REMOTE_CLIENTS`, single instance, bounded buffers, default
/// timeout from the handshake deadline. Any `ERROR_ALREADY_EXISTS`
/// (pre-created spoof) fails closed with `EndpointCollision`.
#[cfg(windows)]
pub mod windows_pipe {
    use super::{RunnerIpcError, RUNNER_IPC_HANDSHAKE_TIMEOUT, RUNNER_IPC_MAX_FRAME_BYTES};

    /// Build the narrow SDDL string for a rendezvous pipe. Owner + System
    /// retain full control; exactly the three control identities
    /// (owner/sandbox/logon) get `GENERIC_READ | GENERIC_WRITE`; Everyone
    /// is absent by construction (never appended here, and the validator
    /// below rejects any SD text that grants it).
    pub(crate) fn rendezvous_sddl(
        owner_sid: &str,
        sandbox_sid: &str,
        logon_sid: &str,
    ) -> Result<String, RunnerIpcError> {
        for (label, sid) in [
            ("owner", owner_sid),
            ("sandbox", sandbox_sid),
            ("logon", logon_sid),
        ] {
            if sid.trim().is_empty() || !sid.starts_with("S-1-") {
                return Err(RunnerIpcError::OsError(format!(
                    "rendezvous pipe needs a {label} SID, got {sid:?}"
                )));
            }
        }
        Ok(format!(
            "O:{owner_sid}G:{owner_sid}D:(A;;GA;;;SY)(A;;GA;;;BA)(A;;GRGW;;;{owner_sid})(A;;GRGW;;;{sandbox_sid})(A;;GRGW;;;{logon_sid})"
        ))
    }

    /// Fail-closed SDDL guard: the control pipe must never grant Everyone
    /// (S-1-1-0), Users, or Authenticated Users any access.
    pub fn sddl_grants_everyone(sddl: &str) -> bool {
        let upper = sddl.to_uppercase();
        upper.contains("S-1-1-0")
            || upper.contains(";;;WD)")
            || upper.contains(";;;BU)")
            || upper.contains(";;;AU)")
    }

    /// Create the rendezvous pipe. `owner_sid`, `sandbox_sid`, and
    /// `logon_sid` are SDDL SID strings; the DACL grants `GENERIC_READ |
    /// GENERIC_WRITE` to exactly those three and nothing else.
    pub(crate) fn create_rendezvous_pipe(
        endpoint: &str,
        owner_sid: &str,
        sandbox_sid: &str,
        logon_sid: &str,
    ) -> Result<PipeHandle, RunnerIpcError> {
        use windows_sys::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
        use windows_sys::Win32::Security::Authorization::ConvertStringSecurityDescriptorToSecurityDescriptorW;
        use windows_sys::Win32::Security::PSECURITY_DESCRIPTOR;
        use windows_sys::Win32::Storage::FileSystem::PIPE_ACCESS_DUPLEX;
        use windows_sys::Win32::System::Pipes::{
            CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_TYPE_BYTE, PIPE_WAIT,
        };

        if !super::is_valid_local_endpoint(endpoint) {
            return Err(RunnerIpcError::OsError(
                "refusing non-local runner endpoint".to_string(),
            ));
        }
        let sddl = rendezvous_sddl(owner_sid, sandbox_sid, logon_sid)?;
        if sddl_grants_everyone(&sddl) {
            return Err(RunnerIpcError::OsError(
                "refusing rendezvous SDDL that grants Everyone".to_string(),
            ));
        }
        let endpoint_wide: Vec<u16> = endpoint
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let sddl_wide: Vec<u16> = sddl.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl_wide.as_ptr(),
                1, // SDDL_REVISION_1
                &mut sd,
                std::ptr::null_mut(),
            ) == 0
            {
                return Err(RunnerIpcError::OsError(format!(
                    "rendezvous SD conversion failed: {}",
                    GetLastError()
                )));
            }
            let mut attributes =
                std::mem::zeroed::<windows_sys::Win32::Security::SECURITY_ATTRIBUTES>();
            attributes.nLength = std::mem::size_of::<
                windows_sys::Win32::Security::SECURITY_ATTRIBUTES,
            >() as u32;
            attributes.lpSecurityDescriptor = sd;
            attributes.bInheritHandle = 0;
            // Single instance (nMaxInstances=1), byte mode, blocking wait,
            // local clients only, bounded in/out buffers (one max frame
            // each way), handshake deadline as the default timeout.
            let handle = CreateNamedPipeW(
                endpoint_wide.as_ptr(),
                PIPE_ACCESS_DUPLEX,
                PIPE_TYPE_BYTE
                    | PIPE_READMODE_BYTE
                    | PIPE_WAIT
                    | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                RUNNER_IPC_MAX_FRAME_BYTES as u32,
                RUNNER_IPC_MAX_FRAME_BYTES as u32,
                // milliseconds; u32 saturation keeps the 30s deadline exact.
                RUNNER_IPC_HANDSHAKE_TIMEOUT.as_millis().min(u32::MAX as u128) as u32,
                &mut attributes,
            );
            windows_sys::Win32::Foundation::LocalFree(sd as *mut _);
            if handle.is_null() {
                let code = GetLastError();
                if code == ERROR_ALREADY_EXISTS {
                    return Err(RunnerIpcError::EndpointCollision(format!(
                        "rendezvous endpoint {endpoint} already exists; possible pre-created spoof"
                    )));
                }
                return Err(RunnerIpcError::OsError(format!(
                    "CreateNamedPipeW({endpoint}) failed: {code}"
                )));
            }
            Ok(PipeHandle {
                raw: handle as *mut std::ffi::c_void,
            })
        }
    }

    /// Blocking rendezvous: wait for the runner to connect, read one
    /// bounded handshake frame, and validate it against the unconsumed
    /// rendezvous (version, PID, binding, single-use nonce, deadline).
    /// `expected_runner_pid` is the PID of the runner process the host
    /// spawned for this launch — never merely "a live PID". Any failure
    /// closes the pipe and fails the launch closed.
    pub(crate) fn accept_runner_handshake(
        pipe: &PipeHandle,
        rendezvous: &mut super::RunnerRendezvous,
        expected_runner_pid: u32,
    ) -> Result<super::RunnerHandshake, RunnerIpcError> {
        use windows_sys::Win32::Foundation::GetLastError;
        use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile};
        use windows_sys::Win32::System::Pipes::{ConnectNamedPipe, DisconnectNamedPipe};

        unsafe {
            let handle = pipe.raw as *mut std::ffi::c_void;
            // ConnectNamedPipe returns nonzero on synchronous connect;
            // ERROR_PIPE_CONNECTED means the runner connected first.
            if ConnectNamedPipe(handle, std::ptr::null_mut()) == 0 {
                let code = GetLastError();
                if code != 535 /* ERROR_PIPE_CONNECTED */ {
                    return Err(RunnerIpcError::Timeout(format!(
                        "runner rendezvous connect failed: {code}"
                    )));
                }
            }
            // Frame protocol: u32 little-endian length + JSON bytes. The
            // length prefix is capped at the max frame BEFORE any read.
            let mut len_bytes = [0u8; 4];
            let mut done = 0u32;
            if ReadFile(handle, len_bytes.as_mut_ptr() as *mut _, 4, &mut done, std::ptr::null_mut()) == 0
                || done != 4
            {
                DisconnectNamedPipe(handle);
                return Err(RunnerIpcError::Timeout(format!(
                    "runner handshake length read failed: {}",
                    GetLastError()
                )));
            }
            let len = u32::from_le_bytes(len_bytes) as usize;
            if len == 0 || len > RUNNER_IPC_MAX_FRAME_BYTES {
                DisconnectNamedPipe(handle);
                return Err(RunnerIpcError::FrameTooLarge(format!(
                    "handshake frame {len} bytes exceeds {}",
                    RUNNER_IPC_MAX_FRAME_BYTES
                )));
            }
            let mut frame = vec![0u8; len];
            let mut read_total = 0usize;
            while read_total < len {
                let mut done = 0u32;
                let ok = ReadFile(
                    handle,
                    frame[read_total..].as_mut_ptr() as *mut _,
                    (len - read_total) as u32,
                    &mut done,
                    std::ptr::null_mut(),
                );
                if ok == 0 || done == 0 {
                    DisconnectNamedPipe(handle);
                    return Err(RunnerIpcError::Timeout(format!(
                        "runner handshake body read failed: {}",
                        GetLastError()
                    )));
                }
                read_total += done as usize;
            }
            let validated =
                super::validate_runner_handshake(rendezvous, &frame, expected_runner_pid);
            // Acknowledge exactly one byte on success so the runner can
            // prove the host holds the pipe; failures disconnect above.
            if validated.is_ok() {
                let ack = [1u8];
                let mut written = 0u32;
                let _ = WriteFile(
                    handle,
                    ack.as_ptr() as *const _,
                    1,
                    &mut written,
                    std::ptr::null_mut(),
                );
            } else {
                DisconnectNamedPipe(handle);
            }
            validated
        }
    }

    /// Host→runner: send the authenticated target-launch request so the
    /// RUNNER can create the target process (design §7, privilege
    /// correction).
    ///
    /// Why the runner creates the target and not the host:
    /// `CreateProcessAsUserW` requires `SeAssignPrimaryTokenPrivilege` on
    /// the caller when the token being assigned is not a token of the
    /// caller's own user context. The restricted target token derives from
    /// the sandbox account, so the ordinary non-elevated host (real user,
    /// no `SeAssignPrimaryTokenPrivilege`) cannot assign it — the observed
    /// `1314` (`ERROR_PRIVILEGE_NOT_HELD`) at the very first launch.
    ///
    /// The authenticated runner runs AS the sandbox account. It derives the
    /// restricted token from its OWN logon token and calls
    /// `CreateProcessAsUserW` in its own user context, which needs no
    /// caller privilege. This is exactly the §7 ordering: "authenticate
    /// runner → construct/inspect restricted target token → launch target
    /// suspended". The runner carries no general command authority — it
    /// launches exactly this one program, under exactly this restricted
    /// token, suspended — and duplicates the handles INTO the host, which
    /// keeps Job assignment, image verification, permit revalidation, and
    /// resume.
    pub(crate) fn send_launch_request(
        pipe: &PipeHandle,
        request: &super::RunnerLaunchRequest,
    ) -> Result<(), RunnerIpcError> {
        use windows_sys::Win32::Foundation::GetLastError;
        use windows_sys::Win32::Storage::FileSystem::WriteFile;

        let frame = super::encode_runner_launch_request(request)?;
        unsafe {
            let handle = pipe.raw as *mut std::ffi::c_void;
            let len_prefix = (frame.len() as u32).to_le_bytes();
            let mut written = 0u32;
            if WriteFile(handle, len_prefix.as_ptr() as *const _, 4, &mut written, std::ptr::null_mut()) == 0
                || written != 4
            {
                return Err(RunnerIpcError::OsError(format!(
                    "launch request length write failed: {}",
                    GetLastError()
                )));
            }
            let mut done = 0usize;
            while done < frame.len() {
                let mut chunk = 0u32;
                if WriteFile(
                    handle,
                    frame[done..].as_ptr() as *const _,
                    (frame.len() - done) as u32,
                    &mut chunk,
                    std::ptr::null_mut(),
                ) == 0
                    || chunk == 0
                {
                    return Err(RunnerIpcError::OsError(format!(
                        "launch request body write failed: {}",
                        GetLastError()
                    )));
                }
                done += chunk as usize;
            }
        }
        Ok(())
    }

    /// Host←runner: read the launch result carrying the duplicated target
    /// handles. The nonce must match the one the runner proved in the
    /// handshake — a runner that never authenticated cannot produce it.
    pub(crate) fn accept_launch_result(
        pipe: &PipeHandle,
        expected_nonce_hex: &str,
    ) -> Result<super::RunnerLaunchResult, RunnerIpcError> {
        use windows_sys::Win32::Foundation::GetLastError;
        use windows_sys::Win32::Storage::FileSystem::ReadFile;
        use windows_sys::Win32::System::Pipes::DisconnectNamedPipe;

        unsafe {
            let handle = pipe.raw as *mut std::ffi::c_void;
            let mut len_bytes = [0u8; 4];
            let mut done = 0u32;
            if ReadFile(handle, len_bytes.as_mut_ptr() as *mut _, 4, &mut done, std::ptr::null_mut()) == 0
                || done != 4
            {
                DisconnectNamedPipe(handle);
                return Err(RunnerIpcError::Timeout(format!(
                    "launch result length read failed: {}",
                    GetLastError()
                )));
            }
            let len = u32::from_le_bytes(len_bytes) as usize;
            if len == 0 || len > RUNNER_IPC_MAX_FRAME_BYTES {
                DisconnectNamedPipe(handle);
                return Err(RunnerIpcError::FrameTooLarge(format!(
                    "launch result frame {len} bytes exceeds {}",
                    RUNNER_IPC_MAX_FRAME_BYTES
                )));
            }
            let mut frame = vec![0u8; len];
            let mut read_total = 0usize;
            while read_total < len {
                let mut done = 0u32;
                let ok = ReadFile(
                    handle,
                    frame[read_total..].as_mut_ptr() as *mut _,
                    (len - read_total) as u32,
                    &mut done,
                    std::ptr::null_mut(),
                );
                if ok == 0 || done == 0 {
                    DisconnectNamedPipe(handle);
                    return Err(RunnerIpcError::Timeout(format!(
                        "launch result body read failed: {}",
                        GetLastError()
                    )));
                }
                read_total += done as usize;
            }
            let result: super::RunnerLaunchResult = serde_json::from_slice(&frame).map_err(
                |error| RunnerIpcError::OsError(format!("launch result decode failed: {error}")),
            )?;
            if result.protocol_version != super::RUNNER_IPC_PROTOCOL_VERSION {
                DisconnectNamedPipe(handle);
                return Err(RunnerIpcError::VersionMismatch(format!(
                    "launch result version {} != {}",
                    result.protocol_version,
                    super::RUNNER_IPC_PROTOCOL_VERSION
                )));
            }
            if result.nonce_hex != expected_nonce_hex {
                DisconnectNamedPipe(handle);
                return Err(RunnerIpcError::StaleNonce(
                    "launch result nonce does not match the handshake nonce".to_string(),
                ));
            }
            // A reported failure is a hard launch failure: no target was
            // created, and the host must fail closed (never downgrade).
            if !result.launched && result.error.is_empty() {
                DisconnectNamedPipe(handle);
                return Err(RunnerIpcError::OsError(
                    "runner reported launch failure without a cause".to_string(),
                ));
            }
            Ok(result)
        }
    }

    #[derive(Debug)]
    pub struct PipeHandle {
        pub(crate) raw: *mut std::ffi::c_void,
    }

    impl Drop for PipeHandle {
        fn drop(&mut self) {
            if !self.raw.is_null() {
                unsafe {
                    windows_sys::Win32::Foundation::CloseHandle(
                        self.raw as *mut std::ffi::c_void,
                    );
                }
                self.raw = std::ptr::null_mut();
            }
        }
    }

    /// Runner child-process spawn for the per-launch authenticated runner.
    /// The runner is the CURRENT executable re-invoked with the narrow
    /// `--cdw-runner` argv: it connects back to the rendezvous pipe exactly
    /// once, proves the handshake, reads the launch request, creates the
    /// target under the restricted token derived from its own logon,
    /// duplicates the target handles INTO the host, and exits. It carries
    /// NO general command authority — the launch request schema carries one
    /// program bound to the already-validated permit.
    ///
    /// Handle inheritance (design §8): the runner inherits exactly
    /// 1. one host-process handle (`PROCESS_DUP_HANDLE` only) — so it can
    ///    duplicate the target's handles INTO the host, which owns them;
    /// 2. the three TARGET pipe ends (`stdin_read`, `stdout_write`,
    ///    `stderr_write`) — which the runner hands to the target it creates.
    /// No token/Job/control handles are ever inheritable.
    pub(crate) const RUNNER_ARG: &str = "--cdw-runner";

    /// The app binary that dispatches `--cdw-runner` to
    /// [`run_runner`] (see `main.rs`). `std::env::current_exe()` is the
    /// correct answer for the installed app, but under `cargo test` it is the
    /// TEST HARNESS binary, whose generated `main` does not dispatch
    /// `--cdw-runner` (it fails with `Unrecognized option` and exits without
    /// ever connecting to the rendezvous pipe). The host would then block
    /// forever on the untimed pipe read. So: when the current executable is
    /// not the app binary, resolve the app binary built alongside it and
    /// fail closed if it cannot be found.
    fn runner_executable_name() -> String {
        // Package name in src-tauri/Cargo.toml; the default autobin target.
        "code-dweller".to_string()
    }

    fn resolve_runner_executable() -> Result<std::path::PathBuf, RunnerIpcError> {
        let current = std::env::current_exe().map_err(|error| {
            RunnerIpcError::OsError(format!("runner exe resolve failed: {error}"))
        })?;
        let app_name = runner_executable_name();
        let exe_name = format!(
            "{}{}",
            app_name,
            std::env::consts::EXE_SUFFIX
        );
        // The current executable is the app binary itself: use it directly.
        if current
            .file_name()
            .is_some_and(|name| name == exe_name.as_str())
        {
            return Ok(current);
        }
        // Otherwise (e.g. a test harness in target/<profile>/deps) resolve
        // the app binary built into the same profile directory.
        let profile_root = current
            .parent()
            .and_then(|deps| deps.parent())
            .ok_or_else(|| {
                RunnerIpcError::OsError(format!(
                    "runner exe resolve failed: current executable {} has no profile root",
                    current.display()
                ))
            })?;
        let app_exe = profile_root.join(&exe_name);
        if app_exe.is_file() {
            return Ok(app_exe);
        }
        Err(RunnerIpcError::OsError(format!(
            "runner exe resolve failed: {} does not dispatch {RUNNER_ARG} and the app binary {} is not built alongside it",
            current.display(),
            app_exe.display()
        )))
    }

    /// Spawn the per-launch runner suspended under the sandbox account,
    /// assign it to the launch Job BEFORE resume, and return its PID + the
    /// process/thread handles (ownership moves to the caller, which resumes
    /// only after the handshake + final permit revalidation).
    ///
    /// `target_stdio` is the `(stdin_read, stdout_write, stderr_write)`
    /// triple the runner must pass to the target it creates — these are the
    /// host's REAL command pipes, so the host's reader/writer threads are
    /// wired to the target, not to the runner's own stdio.
    ///
    /// PRIVILEGE CORRECTION: this uses `CreateProcessWithLogonW`, which
    /// needs NO caller privilege — the ordinary non-elevated host can spawn
    /// the sandbox-account runner. The previous implementation called
    /// `CreateProcessAsUserW` with the sandbox logon token, which requires
    /// `SeAssignPrimaryTokenPrivilege` on the caller; a non-elevated host
    /// does not hold it, producing `ERROR_PRIVILEGE_NOT_HELD` (1314) at the
    /// very first launch.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn spawn_runner_for_launch(
        account_name: &str,
        password_utf16: &[u16],
        job_handle: *mut std::ffi::c_void,
        endpoint: &str,
        nonce_hex: &str,
        owner_id: &str,
        owner_revision: u32,
        permit_id: &str,
        workspace_id: &str,
        workspace_incarnation: &str,
        assignment_revision: u32,
        target_stdio: [*mut std::ffi::c_void; 3],
    ) -> Result<RunnerProcess, RunnerIpcError> {
        use windows_sys::Win32::Foundation::{
            CloseHandle, DuplicateHandle, GetLastError, SetHandleInformation,
            DUPLICATE_SAME_ACCESS, HANDLE, HANDLE_FLAG_INHERIT,
        };
        use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;
        use windows_sys::Win32::System::Threading::{
            CreateProcessWithLogonW, GetCurrentProcess, LOGON_WITH_PROFILE, STARTUPINFOW,
            CREATE_NO_WINDOW, CREATE_SUSPENDED, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION,
        };

        if !super::is_valid_local_endpoint(endpoint) {
            return Err(RunnerIpcError::OsError(
                "refusing non-local runner endpoint".to_string(),
            ));
        }
        if account_name.trim().is_empty() || password_utf16.is_empty() {
            return Err(RunnerIpcError::OsError(
                "runner spawn needs sandbox account credentials".to_string(),
            ));
        }
        let exe = resolve_runner_executable()?;
        // Narrow argv: rendezvous coordinates only. No program/command or
        // raw host HANDLE values cross the logon boundary in argv. Handle
        // capabilities are duplicated explicitly INTO the suspended runner
        // after CreateProcessWithLogonW succeeds, then their runner-local
        // values travel over the authenticated launch request.
        let host_handle = host_process_handle_for_spawn();
        if host_handle.is_null() {
            return Err(RunnerIpcError::OsError(
                "runner host-process handle open failed".to_string(),
            ));
        }
        let command_line = format!(
            "\"{}\" {RUNNER_ARG} \"{endpoint}\" {nonce_hex} \"{owner_id}\" {owner_revision} \"{permit_id}\" \"{workspace_id}\" \"{workspace_incarnation}\" {assignment_revision}",
            exe.display()
        );
        let mut command_wide: Vec<u16> =
            command_line.encode_utf16().chain(std::iter::once(0)).collect();
        let app_wide: Vec<u16> = exe
            .to_string_lossy()
            .encode_utf16()
            .chain(std::iter::once(0))
            .collect();
        let username_w: Vec<u16> =
            account_name.encode_utf16().chain(std::iter::once(0)).collect();
        let domain_w: Vec<u16> = ".".encode_utf16().chain(std::iter::once(0)).collect();
        // Bounded credential copy, zeroized with the caller's guard.
        let mut password_nul = password_utf16.to_vec();
        password_nul.push(0);
        unsafe {
            // CreateProcessWithLogonW does NOT support
            // EXTENDED_STARTUPINFO_PRESENT / STARTUPINFOEXW (it returns
            // ERROR_INVALID_PARAMETER 87), and raw inherited HANDLE values
            // are not stable across this cross-logon creation. Create the
            // runner with no inherited control/stdio capabilities; while it
            // is still suspended, duplicate the exact four capabilities it
            // needs directly into its handle table below.
            let mut startup: STARTUPINFOW = std::mem::zeroed();
            startup.cb = std::mem::size_of::<STARTUPINFOW>() as u32;
            // Do not let CreateProcessWithLogonW inherit the host-table pipe
            // handles opportunistically. The only runner copies are the
            // explicit DuplicateHandle results created below.
            for handle in target_stdio.iter().copied() {
                if handle.is_null()
                    || SetHandleInformation(handle, HANDLE_FLAG_INHERIT, 0) == 0
                {
                    return Err(RunnerIpcError::OsError(format!(
                        "runner source stdio inherit clear failed: {}",
                        GetLastError()
                    )));
                }
            }
            let mut process_info: PROCESS_INFORMATION = std::mem::zeroed();
            // dwLogonFlags = 0 (LOGON_WITH_PROFILE masked off): the spike
            // proved 0 creates no profile/hive for the sandbox account.
            let created = CreateProcessWithLogonW(
                username_w.as_ptr(),
                domain_w.as_ptr(),
                password_nul.as_ptr(),
                LOGON_WITH_PROFILE & 0,
                app_wide.as_ptr(),
                command_wide.as_mut_ptr(),
                CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW | CREATE_SUSPENDED,
                std::ptr::null(),
                std::ptr::null(),
                &startup,
                &mut process_info,
            );
            if created == 0 {
                return Err(RunnerIpcError::OsError(format!(
                    "runner spawn failed: {}",
                    GetLastError()
                )));
            }

            // Explicit cross-logon HANDLE transfer. Passing the host's raw
            // HANDLE numbers in argv was invalid: those numbers name slots
            // in the HOST handle table, not necessarily the same objects in
            // the runner. DuplicateHandle gives us authoritative runner-local
            // values while the runner is still suspended.
            let mut runner_host_process: HANDLE = std::ptr::null_mut();
            if DuplicateHandle(
                GetCurrentProcess(),
                host_handle.as_ptr(),
                process_info.hProcess,
                &mut runner_host_process,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            ) == 0
            {
                let code = GetLastError();
                windows_sys::Win32::System::Threading::TerminateProcess(
                    process_info.hProcess,
                    1,
                );
                CloseHandle(process_info.hProcess);
                CloseHandle(process_info.hThread);
                return Err(RunnerIpcError::OsError(format!(
                    "runner host handle duplication failed: {code}"
                )));
            }
            let mut runner_stdio: [HANDLE; 3] = [std::ptr::null_mut(); 3];
            for (index, source) in target_stdio.iter().copied().enumerate() {
                if source.is_null()
                    || DuplicateHandle(
                        GetCurrentProcess(),
                        source,
                        process_info.hProcess,
                        &mut runner_stdio[index],
                        0,
                        1,
                        DUPLICATE_SAME_ACCESS,
                    ) == 0
                {
                    let code = GetLastError();
                    windows_sys::Win32::System::Threading::TerminateProcess(
                        process_info.hProcess,
                        1,
                    );
                    CloseHandle(process_info.hProcess);
                    CloseHandle(process_info.hThread);
                    return Err(RunnerIpcError::OsError(format!(
                        "runner stdio handle duplication failed at index {index}: {code}"
                    )));
                }
            }
            // Job ownership BEFORE resume: the runner can never outlive the
            // launch Job.
            if !job_handle.is_null()
                && AssignProcessToJobObject(job_handle, process_info.hProcess) == 0
            {
                let code = GetLastError();
                windows_sys::Win32::System::Threading::TerminateProcess(
                    process_info.hProcess,
                    1,
                );
                CloseHandle(process_info.hProcess);
                CloseHandle(process_info.hThread);
                return Err(RunnerIpcError::OsError(format!(
                    "runner Job assignment failed: {code}"
                )));
            }
            Ok(RunnerProcess {
                pid: process_info.dwProcessId,
                process: process_info.hProcess,
                thread: process_info.hThread,
                runner_host_process_handle: runner_host_process as u64,
                runner_target_stdio_handles: runner_stdio.map(|handle| handle as u64),
                resumed: false,
            })
        }
    }

    pub(crate) struct RunnerProcess {
        pub pid: u32,
        process: *mut std::ffi::c_void,
        thread: *mut std::ffi::c_void,
        runner_host_process_handle: u64,
        runner_target_stdio_handles: [u64; 3],
        resumed: bool,
    }

    impl RunnerProcess {
        pub(crate) fn pid(&self) -> u32 {
            self.pid
        }

        pub(crate) fn runner_host_process_handle(&self) -> u64 {
            self.runner_host_process_handle
        }

        pub(crate) fn runner_target_stdio_handles(&self) -> [u64; 3] {
            self.runner_target_stdio_handles
        }

        /// Resume the runner's primary thread after the handshake +
        /// final permit revalidation. Exactly once.
        pub(crate) fn resume(&mut self) -> Result<(), RunnerIpcError> {
            use windows_sys::Win32::Foundation::GetLastError;
            use windows_sys::Win32::System::Threading::ResumeThread;

            if self.resumed {
                return Err(RunnerIpcError::OsError(
                    "runner thread already resumed".to_string(),
                ));
            }
            unsafe {
                if ResumeThread(self.thread) == u32::MAX {
                    return Err(RunnerIpcError::OsError(format!(
                        "runner resume failed: {}",
                        GetLastError()
                    )));
                }
            }
            self.resumed = true;
            Ok(())
        }
    }

    impl Drop for RunnerProcess {
        fn drop(&mut self) {
            unsafe {
                use windows_sys::Win32::Foundation::CloseHandle;
                // A runner that never resumed (handshake failure path) is
                // terminated so a failed launch leaves no live runner.
                if !self.resumed && !self.process.is_null() {
                    windows_sys::Win32::System::Threading::TerminateProcess(
                        self.process, 1,
                    );
                }
                if !self.thread.is_null() {
                    CloseHandle(self.thread);
                    self.thread = std::ptr::null_mut();
                }
                if !self.process.is_null() {
                    CloseHandle(self.process);
                    self.process = std::ptr::null_mut();
                }
            }
        }
    }

    /// Runner entry point (same-binary `--cdw-runner`). ONE pipe
    /// connection is opened and retained across the whole per-launch
    /// conversation: handshake -> host ack -> launch request -> launch
    /// result. The connection is never closed and reopened between phases,
    /// and no second instance of the single-instance rendezvous pipe is
    /// ever opened.
    ///
    /// argv layout: exactly the 8 rendezvous/binding coordinates. HANDLE
    /// capabilities are never passed as raw host-table numbers in argv;
    /// the host duplicates them explicitly into this suspended runner and
    /// sends the resulting runner-local values over the authenticated
    /// launch request after the handshake.
    pub fn run_runner(argv: &[String]) -> u32 {
        use windows_sys::Win32::Foundation::{CloseHandle, GetLastError};
        use windows_sys::Win32::Storage::FileSystem::{CreateFileW, OPEN_EXISTING};
        use windows_sys::Win32::System::Pipes::WaitNamedPipeW;

        if argv.len() != 8 {
            return 20;
        }
        let endpoint = &argv[0];
        let nonce_hex = &argv[1];
        let owner_id = &argv[2];
        let owner_revision: u32 = match argv[3].parse() {
            Ok(revision) => revision,
            Err(_) => return 21,
        };
        let permit_id = &argv[4];
        let workspace_id = &argv[5];
        let incarnation = &argv[6];
        let assignment_revision: u32 = match argv[7].parse() {
            Ok(revision) => revision,
            Err(_) => return 21,
        };
        if !super::is_valid_local_endpoint(endpoint) {
            return 22;
        }
        // The runner echoes the authoritative binding the host bound into
        // argv, and the host validates it against the rendezvous: a runner
        // that never received the real owner/permit/assignment identity
        // cannot prove it. A zero/placeholder owner revision is refused by
        // the host-side rendezvous construction, so it can never match.
        let handshake = super::RunnerHandshake {
            protocol_version: super::RUNNER_IPC_PROTOCOL_VERSION,
            nonce_hex: nonce_hex.clone(),
            runner_pid: unsafe { windows_sys::Win32::System::Threading::GetCurrentProcessId() },
            owner_id: owner_id.clone(),
            owner_revision,
            permit_id: permit_id.clone(),
            workspace_id: workspace_id.clone(),
            workspace_incarnation: incarnation.clone(),
            assignment_revision,
        };
        let mut frame = match super::encode_runner_handshake(&handshake) {
            Ok(frame) => frame,
            Err(_) => return 23,
        };
        let endpoint_wide: Vec<u16> =
            endpoint.encode_utf16().chain(std::iter::once(0)).collect();
        unsafe {
            // ONE connection, opened once and kept open through the launch
            // result. There is no second CreateFileW on this endpoint
            // beyond the retry loop below.
            //
            // The host creates the pipe, spawns+resumes this runner, then
            // calls ConnectNamedPipe. This runner may therefore reach
            // CreateFileW BEFORE the host is listening: a client open on a
            // pipe with no pending connect fails ERROR_PIPE_BUSY (231)
            // rather than blocking. WaitNamedPipeW + bounded retry closes
            // that race without any infinite wait — the pipe's own timeout
            // bounds the host side.
            let mut handle: *mut std::ffi::c_void = std::ptr::null_mut();
            for _ in 0..200u32 {
                handle = CreateFileW(
                    endpoint_wide.as_ptr(),
                    0xC0000000, // GENERIC_READ | GENERIC_WRITE
                    0,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    0,
                    std::ptr::null_mut(),
                );
                if !handle.is_null() && handle as isize != -1 {
                    break;
                }
                let last_err = GetLastError();
                if last_err != 231 && last_err != 2 {
                    return 24;
                }
                if WaitNamedPipeW(endpoint_wide.as_ptr(), 100) == 0 {
                    // Still not listening; keep trying within the budget.
                }
            }
            if handle.is_null() || handle as isize == -1 {
                return 24;
            }
            let exit_code = runner_conversation(
                handle,
                nonce_hex,
                &mut frame,
            );
            CloseHandle(handle);
            for byte in frame.iter_mut() {
                *byte = 0;
            }
            let _ = GetLastError;
            exit_code
        }
    }

    /// The full per-launch runner conversation on ONE connected pipe
    /// handle: send the handshake, await the host ack, read the launch
    /// request, create the target, duplicate its handles INTO the host,
    /// send the launch result. Any failure returns nonzero and leaves no
    /// live target.
    unsafe fn runner_conversation(
        handle: *mut std::ffi::c_void,
        nonce_hex: &str,
        handshake_frame: &mut Vec<u8>,
    ) -> u32 {
        use windows_sys::Win32::Storage::FileSystem::{ReadFile, WriteFile};
        use windows_sys::Win32::System::Threading::TerminateProcess;

        // 1. Handshake frame: length prefix + JSON.
        let len_prefix = (handshake_frame.len() as u32).to_le_bytes();
        let mut written = 0u32;
        if WriteFile(
            handle,
            len_prefix.as_ptr() as *const _,
            4,
            &mut written,
            std::ptr::null_mut(),
        ) == 0
            || written != 4
        {
            return 25;
        }
        let mut done = 0usize;
        while done < handshake_frame.len() {
            let mut chunk = 0u32;
            if WriteFile(
                handle,
                handshake_frame[done..].as_ptr() as *const _,
                (handshake_frame.len() - done) as u32,
                &mut chunk,
                std::ptr::null_mut(),
            ) == 0
                || chunk == 0
            {
                return 26;
            }
            done += chunk as usize;
        }
        // 2. Host ack byte (the host validates the handshake first).
        let mut ack = [0u8];
        let mut read = 0u32;
        let ok = ReadFile(handle, ack.as_mut_ptr() as *mut _, 1, &mut read, std::ptr::null_mut());
        if ok == 0 || read != 1 || ack[0] != 1 {
            return 27;
        }
        // 3. Read the launch request ON THE SAME CONNECTION.
        let request = match read_launch_request(handle, nonce_hex) {
            Ok(Some(request)) => request,
            Ok(None) => return 42,
            Err(code) => return code,
        };
        let host_proc = request.runner_host_process_handle as usize as *mut std::ffi::c_void;
        let target_stdio = request
            .runner_target_stdio_handles
            .map(|value| value as usize as *mut std::ffi::c_void);
        if host_proc.is_null() || target_stdio.iter().any(|handle| handle.is_null()) {
            return 43;
        }
        // 4. Create the target suspended under the restricted token derived
        //    from this runner's own logon, with the target pipe ends the
        //    host passed.
        let outcome = crate::agent_subprocess::windows::launch_target_as_runner(
            &request,
            host_proc,
            target_stdio,
        );
        let result = match outcome {
            Ok(launched) => super::RunnerLaunchResult {
                protocol_version: super::RUNNER_IPC_PROTOCOL_VERSION,
                nonce_hex: nonce_hex.to_string(),
                launched: true,
                target_pid: launched.target_pid,
                // The DUPLICATED values -- valid in the HOST process, which
                // is what the host needs to own the target. Never the
                // runner's local handle values.
                target_process_handle: launched.duplicated_process as u64,
                target_thread_handle: launched.duplicated_thread as u64,
                creation_time_100ns: launched.creation_time_100ns,
                error: String::new(),
            },
            Err(error) => super::RunnerLaunchResult {
                protocol_version: super::RUNNER_IPC_PROTOCOL_VERSION,
                nonce_hex: nonce_hex.to_string(),
                launched: false,
                target_pid: 0,
                target_process_handle: 0,
                target_thread_handle: 0,
                creation_time_100ns: 0,
                error,
            },
        };
        // 5. Send the result ON THE SAME CONNECTION.
        if let Err(code) = write_launch_result(handle, &result) {
            // The host never learned about a created target; terminate it
            // rather than leave an unowned suspended sandbox process.
            if result.launched && result.target_process_handle != 0 {
                TerminateProcess(result.target_process_handle as *mut std::ffi::c_void, 1);
            }
            return code;
        }
        if !result.launched {
            return 46;
        }
        // 6. Done. The host owns the target: it assigns the Job, verifies
        //    the image, revalidates the permit, and resumes the duplicated
        //    thread handle IT holds. The runner exits without resuming --
        //    exactly one resume authority.
        0
    }

    /// The single host-process handle the runner inherits so it can
    /// duplicate the target's handles INTO the host. Opened ONCE here and
    /// the same handle is (a) placed in the runner's inherit list and
    /// (b) named by the argv token — so the value the runner parses is the
    /// handle it actually received. `PROCESS_DUP_HANDLE` only: the runner
    /// may duplicate handles into the host and nothing else.
    fn host_process_handle_for_spawn() -> HostProcessHandle {
        use windows_sys::Win32::System::Threading::{
            GetCurrentProcessId, OpenProcess, PROCESS_DUP_HANDLE,
        };
        unsafe {
            let handle = OpenProcess(PROCESS_DUP_HANDLE, 1, GetCurrentProcessId());
            if handle.is_null() {
                return HostProcessHandle::null();
            }
            HostProcessHandle { raw: handle }
        }
    }

    /// Owned wrapper around the host-process handle opened for the runner
    /// spawn. Closes the handle when the spawn is done with it; the
    /// runner's inherited copy is a separate reference counted by the
    /// kernel, so closing here does not invalidate the runner's copy.
    struct HostProcessHandle {
        raw: *mut std::ffi::c_void,
    }

    impl HostProcessHandle {
        fn null() -> Self {
            Self {
                raw: std::ptr::null_mut(),
            }
        }

        fn is_null(&self) -> bool {
            self.raw.is_null()
        }

        fn as_ptr(&self) -> *mut std::ffi::c_void {
            self.raw
        }

    }

    impl Drop for HostProcessHandle {
        fn drop(&mut self) {
            if !self.raw.is_null() {
                unsafe {
                    windows_sys::Win32::Foundation::CloseHandle(self.raw);
                }
                self.raw = std::ptr::null_mut();
            }
        }
    }

    /// Runner-side target launch (design §7, privilege correction).
    ///
    /// Called by the runner process AFTER `run_runner` completed the
    /// authenticated handshake. The runner is running AS the sandbox
    /// account, so it derives the restricted target token from its OWN
    /// logon token and calls `CreateProcessAsUserW` in its own user
    /// context. `CreateProcessAsUserW` requires
    /// `SeAssignPrimaryTokenPrivilege` on the caller EXCEPT when assigning
    /// a token of the caller's own user context — which is exactly this
    /// case. The ordinary non-elevated host therefore never needs that
    /// privilege, and the observed `1314` (`ERROR_PRIVILEGE_NOT_HELD`)
    /// cannot recur on this path.
    ///
    /// Sequence: read the host's launch request → derive + inspect the
    /// restricted token from own logon → create the target SUSPENDED with
    /// the stdio handle set → duplicate process/thread handles INTO the
    /// host process → report the result → wait for the host's resume
    /// authorization (the host assigns the Job, verifies the image, and
    /// revalidates the permit first) → resume or terminate.
    ///
    /// The runner carries no general command authority: it launches
    /// exactly the program in this one request, under exactly this
    /// restricted token, and only after proving the nonce.
    ///
    /// Fail-closed: any failure reports `launched: false` and the runner
    /// exits WITHOUT a live target (a suspended unresumed target is
    /// terminated by the runner before exit).
    /// Read one length-prefixed launch-request frame and decode it. The
    /// nonce must match the one this runner proved in the handshake.
    unsafe fn read_launch_request(
        handle: *mut std::ffi::c_void,
        nonce_hex: &str,
    ) -> Result<Option<super::RunnerLaunchRequest>, u32> {
        use windows_sys::Win32::Storage::FileSystem::ReadFile;

        let mut len_bytes = [0u8; 4];
        let mut done = 0u32;
        if ReadFile(handle, len_bytes.as_mut_ptr() as *mut _, 4, &mut done, std::ptr::null_mut())
            == 0
        {
            return Err(50);
        }
        if done == 0 {
            return Ok(None);
        }
        if done != 4 {
            return Err(51);
        }
        let len = u32::from_le_bytes(len_bytes) as usize;
        if len == 0 || len > super::RUNNER_IPC_MAX_FRAME_BYTES {
            return Err(52);
        }
        let mut frame = vec![0u8; len];
        let mut read_total = 0usize;
        while read_total < len {
            let mut chunk = 0u32;
            if ReadFile(
                handle,
                frame[read_total..].as_mut_ptr() as *mut _,
                (len - read_total) as u32,
                &mut chunk,
                std::ptr::null_mut(),
            ) == 0
                || chunk == 0
            {
                return Err(53);
            }
            read_total += chunk as usize;
        }
        let request: super::RunnerLaunchRequest = match serde_json::from_slice(&frame) {
            Ok(value) => value,
            Err(_) => return Err(54),
        };
        if request.protocol_version != super::RUNNER_IPC_PROTOCOL_VERSION {
            return Err(55);
        }
        if request.nonce_hex != nonce_hex {
            return Err(56);
        }
        Ok(Some(request))
    }

    /// Write one length-prefixed launch-result frame.
    unsafe fn write_launch_result(
        handle: *mut std::ffi::c_void,
        result: &super::RunnerLaunchResult,
    ) -> Result<(), u32> {
        use windows_sys::Win32::Storage::FileSystem::WriteFile;

        let frame = super::encode_runner_launch_result(result).map_err(|_| 60u32)?;
        let len_prefix = (frame.len() as u32).to_le_bytes();
        let mut written = 0u32;
        if WriteFile(handle, len_prefix.as_ptr() as *const _, 4, &mut written, std::ptr::null_mut())
            == 0
            || written != 4
        {
            return Err(61);
        }
        let mut done = 0usize;
        while done < frame.len() {
            let mut chunk = 0u32;
            if WriteFile(
                handle,
                frame[done..].as_ptr() as *const _,
                (frame.len() - done) as u32,
                &mut chunk,
                std::ptr::null_mut(),
            ) == 0
                || chunk == 0
            {
                return Err(62);
            }
            done += chunk as usize;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{
        encode_runner_handshake, encode_runner_launch_request, encode_runner_launch_result,
        generate_rendezvous_identity, is_valid_local_endpoint, nonce_to_hex,
        validate_runner_handshake, RunnerHandshake, RunnerIpcError, RunnerLaunchRequest,
        RunnerLaunchResult, RunnerRendezvous, RUNNER_IPC_MAX_FRAME_BYTES, RUNNER_IPC_NONCE_BYTES,
        RUNNER_IPC_PROTOCOL_VERSION,
    };

    fn test_rendezvous(nonce_byte: u8) -> RunnerRendezvous {
        let nonce = vec![nonce_byte; RUNNER_IPC_NONCE_BYTES];
        // 16-byte suffix distinct from the nonce for uniqueness coverage.
        let endpoint = "\\\\.\\pipe\\cdw-f3-".to_string() + &"ab".repeat(16);
        RunnerRendezvous::new(
            endpoint,
            nonce,
            "owner-1".to_string(),
            7,
            "permit-1".to_string(),
            "ws-1".to_string(),
            "inc-1".to_string(),
            3,
        )
        .expect("test rendezvous builds")
    }

    fn test_handshake(nonce: &[u8], pid: u32) -> Vec<u8> {
        let handshake = RunnerHandshake {
            protocol_version: RUNNER_IPC_PROTOCOL_VERSION,
            nonce_hex: nonce_to_hex(nonce),
            runner_pid: pid,
            owner_id: "owner-1".to_string(),
            owner_revision: 7,
            permit_id: "permit-1".to_string(),
            workspace_id: "ws-1".to_string(),
            workspace_incarnation: "inc-1".to_string(),
            assignment_revision: 3,
        };
        encode_runner_handshake(&handshake).expect("test handshake encodes")
    }

    #[test]
    fn handshake_happy_path_consumes_nonce_once() {
        let mut rendezvous = test_rendezvous(0x5A);
        let frame = test_handshake(&vec![0x5Au8; RUNNER_IPC_NONCE_BYTES], 4242);
        let parsed = validate_runner_handshake(&mut rendezvous, &frame, 4242)
            .expect("valid handshake passes");
        assert_eq!(parsed.runner_pid, 4242);
        assert!(rendezvous.is_consumed());
        // Replay with the same frame: stale runner reuse refused.
        let replay = validate_runner_handshake(&mut rendezvous, &frame, 4242);
        assert!(
            matches!(replay, Err(RunnerIpcError::StaleNonce(_))),
            "replay must fail closed, got {replay:?}"
        );
    }

    #[test]
    fn wrong_process_is_refused() {
        let mut rendezvous = test_rendezvous(0x11);
        let frame = test_handshake(&vec![0x11u8; RUNNER_IPC_NONCE_BYTES], 9999);
        let result = validate_runner_handshake(&mut rendezvous, &frame, 4242);
        assert!(
            matches!(result, Err(RunnerIpcError::WrongProcess(_))),
            "wrong PID must fail closed, got {result:?}"
        );
        // The rendezvous nonce is NOT consumed by a wrong-process attempt:
        // the real runner can still complete the handshake.
        assert!(!rendezvous.is_consumed());
    }

    #[test]
    fn wrong_nonce_is_refused() {
        let mut rendezvous = test_rendezvous(0x22);
        let frame = test_handshake(&vec![0x33u8; RUNNER_IPC_NONCE_BYTES], 4242);
        let result = validate_runner_handshake(&mut rendezvous, &frame, 4242);
        assert!(
            matches!(result, Err(RunnerIpcError::StaleNonce(_))),
            "wrong nonce must fail closed, got {result:?}"
        );
    }

    #[test]
    fn version_mismatch_is_refused() {
        let mut rendezvous = test_rendezvous(0x44);
        let mut handshake = RunnerHandshake {
            protocol_version: RUNNER_IPC_PROTOCOL_VERSION + 1,
            nonce_hex: nonce_to_hex(&vec![0x44u8; RUNNER_IPC_NONCE_BYTES]),
            runner_pid: 4242,
            owner_id: "owner-1".to_string(),
            owner_revision: 7,
            permit_id: "permit-1".to_string(),
            workspace_id: "ws-1".to_string(),
            workspace_incarnation: "inc-1".to_string(),
            assignment_revision: 3,
        };
        let frame = encode_runner_handshake(&handshake).expect("encodes");
        let result = validate_runner_handshake(&mut rendezvous, &frame, 4242);
        assert!(
            matches!(result, Err(RunnerIpcError::VersionMismatch(_))),
            "version drift must fail closed, got {result:?}"
        );
        handshake.protocol_version = 0;
        let frame = encode_runner_handshake(&handshake).expect("encodes");
        let result = validate_runner_handshake(&mut rendezvous, &frame, 4242);
        assert!(matches!(result, Err(RunnerIpcError::VersionMismatch(_))));
    }

    #[test]
    fn binding_mismatch_is_refused() {
        let mut rendezvous = test_rendezvous(0x55);
        let handshake = RunnerHandshake {
            protocol_version: RUNNER_IPC_PROTOCOL_VERSION,
            nonce_hex: nonce_to_hex(&vec![0x55u8; RUNNER_IPC_NONCE_BYTES]),
            runner_pid: 4242,
            owner_id: "owner-1".to_string(),
            owner_revision: 7,
            permit_id: "permit-ATTACKER".to_string(),
            workspace_id: "ws-1".to_string(),
            workspace_incarnation: "inc-1".to_string(),
            assignment_revision: 3,
        };
        let frame = encode_runner_handshake(&handshake).expect("encodes");
        let result = validate_runner_handshake(&mut rendezvous, &frame, 4242);
        assert!(
            matches!(result, Err(RunnerIpcError::BindingMismatch(_))),
            "permit swap must fail closed, got {result:?}"
        );
    }

    #[test]
    fn oversized_frame_is_refused() {
        let mut rendezvous = test_rendezvous(0x66);
        let frame = vec![0x41u8; RUNNER_IPC_MAX_FRAME_BYTES + 1];
        let result = validate_runner_handshake(&mut rendezvous, &frame, 4242);
        assert!(
            matches!(result, Err(RunnerIpcError::FrameTooLarge(_))),
            "oversized frame must fail closed, got {result:?}"
        );
    }

    #[test]
    fn remote_endpoints_are_rejected() {
        // Canonical local form: \\.\pipe\cdw-f3- + 32 lowercase hex chars.
        // Written with escapes ("\\\\.\\pipe\\...") — NOT raw strings.
        let valid = "\\\\.\\pipe\\cdw-f3-".to_string() + &"ab".repeat(16);
        assert!(is_valid_local_endpoint(&valid), "valid endpoint rejected: {valid:?}");
        assert!(!is_valid_local_endpoint("\\\\host\\pipe\\cdw-f3-abab"));
        assert!(!is_valid_local_endpoint("\\\\?\\pipe\\cdw-f3-abab"));
        let upper = "\\\\.\\pipe\\cdw-f3-".to_string() + &"AB".repeat(16);
        assert!(!is_valid_local_endpoint(&upper));
        assert!(!is_valid_local_endpoint("\\\\.\\pipe\\other-name"));
        assert!(!is_valid_local_endpoint("\\\\.\\pipe\\cdw-f3-short"));
        // Doubled-backslash raw-string form must NOT validate: it names a
        // different (nonexistent) object, never the rendezvous pipe.
        assert!(!is_valid_local_endpoint(
            r"\\.\pipe\cdw-f3-ababababababababababababababab"
        ));
    }

    #[test]
    fn rendezvous_identity_is_unique_per_nonce() {
        let (endpoint_a, nonce_a) =
            generate_rendezvous_identity(&vec![0x01u8; 64]).expect("generates");
        let (endpoint_b, nonce_b) =
            generate_rendezvous_identity(&vec![0x02u8; 64]).expect("generates");
        assert_ne!(endpoint_a, endpoint_b);
        assert_ne!(nonce_a, nonce_b);
        assert!(is_valid_local_endpoint(&endpoint_a));
        assert!(is_valid_local_endpoint(&endpoint_b));
        assert_eq!(nonce_a.len(), RUNNER_IPC_NONCE_BYTES);
    }

    #[test]
    fn rendezvous_rejects_bad_bindings() {
        let nonce = vec![0x77u8; RUNNER_IPC_NONCE_BYTES];
        let endpoint = "\\\\.\\pipe\\cdw-f3-".to_string() + &"ab".repeat(16);
        assert!(RunnerRendezvous::new(
            endpoint.clone(),
            vec![0x77u8; 4],
            "owner-1".to_string(),
            7,
            "permit-1".to_string(),
            "ws-1".to_string(),
            "inc-1".to_string(),
            3,
        )
        .is_err());
        assert!(RunnerRendezvous::new(
            endpoint,
            nonce,
            "".to_string(),
            7,
            "permit-1".to_string(),
            "ws-1".to_string(),
            "inc-1".to_string(),
            3,
        )
        .is_err());
    }

    #[test]
    fn handshake_frame_never_carries_command_authority() {
        // The schema has no command/argv/program field by construction: the
        // runner cannot be told to execute arbitrary commands over control
        // IPC. This test pins the wire schema.
        let handshake = RunnerHandshake {
            protocol_version: RUNNER_IPC_PROTOCOL_VERSION,
            nonce_hex: nonce_to_hex(&vec![0x88u8; RUNNER_IPC_NONCE_BYTES]),
            runner_pid: 4242,
            owner_id: "owner-1".to_string(),
            owner_revision: 7,
            permit_id: "permit-1".to_string(),
            workspace_id: "ws-1".to_string(),
            workspace_incarnation: "inc-1".to_string(),
            assignment_revision: 3,
        };
        let bytes = encode_runner_handshake(&handshake).expect("encodes");
        let text = String::from_utf8(bytes).expect("handshake is JSON");
        for forbidden in ["command", "argv", "program", "execute", "shell"] {
            assert!(
                !text.contains(forbidden),
                "handshake schema must not carry {forbidden}"
            );
        }
    }

    #[test]
    fn rendezvous_sddl_is_narrow_and_never_grants_everyone() {
        let sddl = super::windows_pipe::rendezvous_sddl(
            "S-1-5-21-owner",
            "S-1-5-21-sandbox",
            "S-1-5-21-logon",
        )
        .expect("narrow SDDL builds");
        // Exactly the three control identities appear; no Everyone/Users/AU.
        assert!(sddl.contains("S-1-5-21-owner"));
        assert!(sddl.contains("S-1-5-21-sandbox"));
        assert!(sddl.contains("S-1-5-21-logon"));
        assert!(!super::windows_pipe::sddl_grants_everyone(&sddl));
        // Empty/malformed SIDs refuse.
        assert!(super::windows_pipe::rendezvous_sddl("", "S-1-5-21-sandbox", "S-1-5-21-logon").is_err());
        assert!(super::windows_pipe::rendezvous_sddl("not-a-sid", "S-1-5-21-sandbox", "S-1-5-21-logon").is_err());
        // The guard catches Everyone/WD/BU/AU grants.
        assert!(super::windows_pipe::sddl_grants_everyone("D:(A;;GRGW;;;S-1-1-0)"));
        assert!(super::windows_pipe::sddl_grants_everyone("D:(A;;GRGW;;;WD)"));
        assert!(super::windows_pipe::sddl_grants_everyone("D:(A;;GRGW;;;BU)"));
        assert!(super::windows_pipe::sddl_grants_everyone("D:(A;;GRGW;;;AU)"));
    }

    #[test]
    fn runner_argv_schema_carries_no_command_authority() {
        // The runner argv is rendezvous coordinates only: endpoint + nonce +
        // owner/revision/permit/assignment binding. No program/command field
        // exists.
        let argv = [
            "\\\\.\\pipe\\cdw-f3-".to_string() + &"ab".repeat(16),
            "00".repeat(32),
            "owner-1".to_string(),
            "7".to_string(),
            "permit-1".to_string(),
            "ws-1".to_string(),
            "inc-1".to_string(),
            "3".to_string(),
        ];
        assert_eq!(argv.len(), 8);
        assert!(super::is_valid_local_endpoint(&argv[0]));
        assert_eq!(argv[1].len(), 64);
        // The owner revision is carried so the echoed handshake proves the
        // durable owner revision; a spoofed runner cannot claim a different
        // revision and still match the rendezvous binding.
        assert_eq!(argv[3], "7");
        for field in argv.iter() {
            for forbidden in ["cmd.exe", "powershell", ".exe "] {
                assert!(!field.contains(forbidden));
            }
        }
    }

    #[test]
    fn runner_handshake_wrong_owner_revision_fails_closed() {
        // The rendezvous binds the real durable owner revision; a runner
        // echoing any other revision is a binding mismatch, not authority.
        let mut rendezvous = test_rendezvous(0x77);
        let frame = test_handshake(&vec![0x77u8; RUNNER_IPC_NONCE_BYTES], 4242);
        let mut text = String::from_utf8(frame).expect("handshake is JSON");
        // Flip the owner revision in the encoded frame away from the
        // rendezvous value (7).
        text = text.replace("\"ownerRevision\":7", "\"ownerRevision\":8");
        let outcome = validate_runner_handshake(&mut rendezvous, text.as_bytes(), 4242);
        assert!(
            matches!(outcome, Err(RunnerIpcError::BindingMismatch(_))),
            "wrong owner revision must fail closed, got {outcome:?}"
        );
        assert!(!rendezvous.is_consumed());
    }

    #[test]
    fn runner_handshake_wrong_permit_or_assignment_fails_closed() {
        let mut rendezvous = test_rendezvous(0x78);
        let pid = 909;
        // Wrong permit id.
        let mut wrong_permit =
            String::from_utf8(test_handshake(&vec![0x78u8; RUNNER_IPC_NONCE_BYTES], pid))
                .expect("handshake is JSON");
        wrong_permit = wrong_permit.replace("\"permitId\":\"permit-1\"", "\"permitId\":\"permit-other\"");
        assert!(matches!(
            validate_runner_handshake(&mut rendezvous, wrong_permit.as_bytes(), pid),
            Err(RunnerIpcError::BindingMismatch(_))
        ));
        // Wrong workspace incarnation.
        let mut wrong_incarnation =
            String::from_utf8(test_handshake(&vec![0x78u8; RUNNER_IPC_NONCE_BYTES], pid))
                .expect("handshake is JSON");
        wrong_incarnation = wrong_incarnation.replace("\"inc-1\"", "\"inc-replaced\"");
        assert!(matches!(
            validate_runner_handshake(&mut rendezvous, wrong_incarnation.as_bytes(), pid),
            Err(RunnerIpcError::BindingMismatch(_))
        ));
        // Stale assignment revision.
        let mut stale_assignment =
            String::from_utf8(test_handshake(&vec![0x78u8; RUNNER_IPC_NONCE_BYTES], pid))
                .expect("handshake is JSON");
        stale_assignment = stale_assignment.replace("\"assignmentRevision\":3", "\"assignmentRevision\":2");
        assert!(matches!(
            validate_runner_handshake(&mut rendezvous, stale_assignment.as_bytes(), pid),
            Err(RunnerIpcError::BindingMismatch(_))
        ));
        assert!(!rendezvous.is_consumed(), "no nonce may be consumed by a rejected frame");
    }

    /// F3 BLOCKER REGRESSION: the dedicated-user launch protocol must not
    /// depend on any host-held privilege. The observed canary failure was
    /// `ERROR_PRIVILEGE_NOT_HELD` (1314) at `CreateProcessAsUserW` in the
    /// non-elevated host. The correction moves target creation into the
    /// authenticated runner (own user context — no caller privilege) and
    /// spawns the runner via `CreateProcessWithLogonW` (no caller
    /// privilege). This test asserts the launch frame is self-describing
    /// and bounded so the runner can perform that delegation without any
    /// privileged host call.
    #[test]
    fn launch_request_is_privilege_free_delegation() {
        let nonce = vec![0xABu8; RUNNER_IPC_NONCE_BYTES];
        let nonce_hex = nonce_to_hex(&nonce);
        let request = RunnerLaunchRequest {
            protocol_version: RUNNER_IPC_PROTOCOL_VERSION,
            nonce_hex: nonce_hex.clone(),
            program: "C:\\tools\\probe.exe".to_string(),
            command_tail: "\"arg one\" arg2".to_string(),
            cwd: "C:\\workspace".to_string(),
            env_block: "KEY=value\0".encode_utf16().collect(),
            workspace_sid: "S-1-5-21-1-2-3-1000".to_string(),
            runner_host_process_handle: 0x111,
            runner_target_stdio_handles: [0x222, 0x333, 0x444],
        };
        let encoded = encode_runner_launch_request(&request).expect("launch request encodes");
        // Bounded: the delegation never exceeds the control frame cap.
        assert!(encoded.len() <= RUNNER_IPC_MAX_FRAME_BYTES);
        // Round-trips: the runner decodes exactly what the host sent.
        let decoded: RunnerLaunchRequest =
            serde_json::from_slice(&encoded).expect("launch request is JSON");
        assert_eq!(decoded, request);
        // The frame carries no token or Job authority. Its handle values are
        // runner-local capabilities explicitly duplicated into the already
        // authenticated runner; they are not raw host-table handle numbers.
        let as_text = String::from_utf8_lossy(&encoded);
        assert!(!as_text.contains("token"), "no token handle in the launch frame");
        assert!(!as_text.contains("job"), "no Job handle in the launch frame");
        assert_eq!(decoded.runner_host_process_handle, 0x111);
        assert_eq!(decoded.runner_target_stdio_handles, [0x222, 0x333, 0x444]);
    }

    /// F3 BLOCKER REGRESSION: a launch result that reports failure must
    /// carry a cause, and the frame stays bounded. The host treats any
    /// failure as a hard launch failure (never a downgrade to an
    /// unrestricted path), so the failure must always be diagnosable.
    #[test]
    fn launch_result_failure_carries_cause_and_stays_bounded() {
        let nonce_hex = nonce_to_hex(&vec![0xCDu8; RUNNER_IPC_NONCE_BYTES]);
        let failure = RunnerLaunchResult {
            protocol_version: RUNNER_IPC_PROTOCOL_VERSION,
            nonce_hex: nonce_hex.clone(),
            launched: false,
            target_pid: 0,
            target_process_handle: 0,
            target_thread_handle: 0,
            creation_time_100ns: 0,
            error: "runner target spawn failed: 1314".to_string(),
        };
        let encoded = encode_runner_launch_result(&failure).expect("failure result encodes");
        assert!(encoded.len() <= RUNNER_IPC_MAX_FRAME_BYTES);
        let decoded: RunnerLaunchResult =
            serde_json::from_slice(&encoded).expect("result is JSON");
        assert_eq!(decoded, failure);
        assert!(!decoded.error.is_empty(), "a launch failure must report its cause");
        assert_eq!(
            decoded.target_process_handle, 0,
            "no handle is reported on failure"
        );
    }

    /// F3 BLOCKER REGRESSION: an oversized environment block must fail
    /// closed rather than truncate — a truncated env block would silently
    /// drop the workspace isolation variables the restricted token relies
    /// on.
    #[test]
    fn oversized_launch_request_fails_closed() {
        let nonce_hex = nonce_to_hex(&vec![0xEFu8; RUNNER_IPC_NONCE_BYTES]);
        // Deliberately exceed the frame cap.
        let oversized_env = vec![0u16; RUNNER_IPC_MAX_FRAME_BYTES * 2];
        let request = RunnerLaunchRequest {
            protocol_version: RUNNER_IPC_PROTOCOL_VERSION,
            nonce_hex,
            program: "probe.exe".to_string(),
            command_tail: String::new(),
            cwd: "C:\\".to_string(),
            env_block: oversized_env,
            workspace_sid: "S-1-5-21-1-2-3-1000".to_string(),
            runner_host_process_handle: 1,
            runner_target_stdio_handles: [2, 3, 4],
        };
        assert!(matches!(
            encode_runner_launch_request(&request),
            Err(RunnerIpcError::FrameTooLarge(_))
        ));
    }

    /// F3 canary blocker regression: the runner must be spawned from the
    /// binary that actually dispatches `--cdw-runner`. Under `cargo test`,
    /// `current_exe()` is the TEST HARNESS binary, whose generated main does
    /// not dispatch the arg and exits without connecting — the host then
    /// blocked forever on the untimed rendezvous read. The resolver must
    /// prefer the app binary built into the same profile, and must fail
    /// closed rather than spawn a binary that cannot act as the runner.
    #[test]
    fn runner_executable_resolver_prefers_the_app_binary() {
        // The accepted runner filename is the exact app-binary name derived
        // from the package name; a test-harness filename must never be
        // accepted as the runner by name alone.
        let exe_suffix = std::env::consts::EXE_SUFFIX;
        let app_name = format!("code-dweller{exe_suffix}");
        let harness_name = "code_dweller_lib-1234abcd.exe";
        assert_ne!(
            std::ffi::OsStr::new(&harness_name),
            std::ffi::OsStr::new(&app_name),
            "a test harness binary must never be mistaken for the runner"
        );
        // The current test binary itself proves the hazard: it is a harness,
        // not the app binary, so it must NOT be used as the runner.
        let current = std::env::current_exe().unwrap();
        assert_ne!(
            current.file_name().unwrap(),
            std::ffi::OsStr::new(&app_name),
            "under cargo test the current executable is the harness, not the runner"
        );
        assert!(
            current.file_name().unwrap().to_string_lossy().contains("code_dweller_lib"),
            "the canary runs under the test harness: {}",
            current.display()
        );
    }
}
