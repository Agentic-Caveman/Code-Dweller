use crate::protected_policy::ActionOrigin;
use std::path::PathBuf;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AgentSubprocessOutput {
    pub(crate) exit_code: Option<i32>,
    pub(crate) native_exit_code: Option<u32>,
    pub(crate) stdout: String,
    pub(crate) stderr: String,
    pub(crate) containment: &'static str,
    pub(crate) containment_warning: Option<String>,
    pub(crate) runtime: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AgentSubprocessError {
    OsSpawn { code: u32, cause: String },
    Runtime(String),
}

impl std::fmt::Display for AgentSubprocessError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OsSpawn { cause, .. } | Self::Runtime(cause) => formatter.write_str(cause),
        }
    }
}

impl From<String> for AgentSubprocessError {
    fn from(value: String) -> Self {
        Self::Runtime(value)
    }
}

#[allow(dead_code)] // Explicit PowerShell fallback lane; Flint never auto-falls through.
pub(crate) async fn spawn_agent_shell(
    command: String,
    cwd: PathBuf,
    envs: Vec<(String, String)>,
) -> Result<AgentSubprocessOutput, AgentSubprocessError> {
    #[cfg(windows)]
    {
        tokio::task::spawn_blocking(move || windows::spawn_restricted(command, cwd, envs))
            .await
            .map_err(|error| {
                AgentSubprocessError::Runtime(format!("agent subprocess worker failed: {error}"))
            })?
    }
    #[cfg(not(windows))]
    {
        let output = tokio::process::Command::new("sh")
            .args(["-c", &command])
            .current_dir(&cwd)
            .envs(envs)
            .output()
            .await
            .map_err(|error| AgentSubprocessError::Runtime(format!("command failed: {error}")))?;
        Ok(AgentSubprocessOutput {
            exit_code: output.status.code(),
            native_exit_code: output.status.code().map(|code| code as u32),
            stdout: String::from_utf8_lossy(&output.stdout).to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
            containment: "agent-default-posix-unrestricted",
            containment_warning: None,
            runtime: "sh".to_string(),
        })
    }
}

/// Launch an already-resolved executable directly through the same containment
/// boundary as the legacy shell lane. Flint supplies argv, streaming stdin, and
/// a sanitized environment, so no host shell or PATH lookup participates.
pub(crate) fn spawn_agent_program_blocking(
    program: PathBuf,
    args: Vec<String>,
    cwd: PathBuf,
    envs: Vec<(String, String)>,
    stdin: Box<dyn std::io::Read + Send>,
) -> Result<AgentSubprocessOutput, AgentSubprocessError> {
    #[cfg(windows)]
    {
        windows::spawn_restricted_program(program, args, cwd, envs, stdin)
    }
    #[cfg(not(windows))]
    {
        use std::process::{Command, Stdio};
        let mut child = Command::new(&program)
            .args(&args)
            .current_dir(&cwd)
            .env_clear()
            .envs(envs)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| AgentSubprocessError::Runtime(format!("command failed: {error}")))?;
        let stdin_writer = child.stdin.take().map(|mut child_stdin| {
            std::thread::spawn(move || {
                let mut stdin = stdin;
                std::io::copy(&mut stdin, &mut child_stdin)
            })
        });
        let output = child
            .wait_with_output()
            .map_err(|error| AgentSubprocessError::Runtime(format!("wait command: {error}")))?;
        if let Some(writer) = stdin_writer {
            writer
                .join()
                .map_err(|_| AgentSubprocessError::Runtime("stdin writer failed".to_string()))?
                .map_err(|error| AgentSubprocessError::Runtime(format!("write stdin: {error}")))?;
        }
        Ok(AgentSubprocessOutput {
            exit_code: output.status.code(),
            native_exit_code: output.status.code().map(|code| code as u32),
            stdout: String::from_utf8_lossy(&output.stdout).to_string(),
            stderr: String::from_utf8_lossy(&output.stderr).to_string(),
            containment: "agent-default-posix-unrestricted",
            containment_warning: None,
            runtime: program.to_string_lossy().to_string(),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SpawnProvenance {
    AgentTool,
    BrokerApprovedPersistence,
    #[allow(dead_code)]
    InternalApp,
    UserUi,
}

impl SpawnProvenance {
    pub(crate) fn is_agent_raw_shell(self) -> bool {
        matches!(self, Self::AgentTool)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ContainmentProfile {
    AgentDefault,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PersistenceSurface {
    ScheduledTask,
    Service,
    RegistryRun,
    StartupFolder,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ContainmentDenial {
    pub(crate) action_class: &'static str,
    pub(crate) matched_boundary: &'static str,
    pub(crate) reason: String,
    pub(crate) safe_alternative: String,
    pub(crate) broker_path_available: bool,
    pub(crate) retry_raw_path_pointless: bool,
    pub(crate) surface: Option<PersistenceSurface>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum ContainmentDecision {
    AllowTrusted,
    AllowContained(ContainmentProfile),
    Redirect(crate::router_redirect::ToolRedirect),
    Deny(ContainmentDenial),
}

pub(crate) fn provenance_for_origin(origin: ActionOrigin) -> SpawnProvenance {
    match origin {
        ActionOrigin::UserApprovedBroker => SpawnProvenance::BrokerApprovedPersistence,
        ActionOrigin::UserUi => SpawnProvenance::UserUi,
        ActionOrigin::AgentSubprocess | ActionOrigin::AutonomousPreapproved => {
            SpawnProvenance::AgentTool
        }
    }
}

pub(crate) fn evaluate_agent_command(
    origin: ActionOrigin,
    command: &str,
    user_explicit_verbatim_shell: bool,
) -> ContainmentDecision {
    evaluate_for_provenance(
        provenance_for_origin(origin),
        command,
        user_explicit_verbatim_shell,
    )
}

pub(crate) fn evaluate_for_provenance(
    provenance: SpawnProvenance,
    command: &str,
    user_explicit_verbatim_shell: bool,
) -> ContainmentDecision {
    if !provenance.is_agent_raw_shell() {
        return ContainmentDecision::AllowTrusted;
    }
    if let Some(surface) = detect_persistence_surface(command) {
        return ContainmentDecision::Deny(host_persistence_denial(surface));
    }
    if detects_elevated_launch(command) {
        return ContainmentDecision::Deny(elevated_launch_denial());
    }
    if !user_explicit_verbatim_shell {
        if let crate::router_redirect::RedirectClassification::Redirect(redirect) =
            crate::router_redirect::classify(command)
        {
            return ContainmentDecision::Redirect(redirect);
        }
    }
    ContainmentDecision::AllowContained(ContainmentProfile::AgentDefault)
}

pub(crate) fn detect_persistence_surface(command: &str) -> Option<PersistenceSurface> {
    let normalized = normalize_command(command);
    if scheduled_task_attempt(&normalized) {
        return Some(PersistenceSurface::ScheduledTask);
    }
    if service_attempt(&normalized) {
        return Some(PersistenceSurface::Service);
    }
    if registry_run_attempt(&normalized) {
        return Some(PersistenceSurface::RegistryRun);
    }
    if startup_folder_attempt(&normalized) {
        return Some(PersistenceSurface::StartupFolder);
    }
    None
}

fn host_persistence_denial(surface: PersistenceSurface) -> ContainmentDenial {
    ContainmentDenial {
        action_class: "action:host-persistence",
        matched_boundary: "host_persistence",
        reason: format!(
            "raw agent shell attempted to create or mutate {} persistence",
            surface.label()
        ),
        safe_alternative: "Submit the exact request through the typed host-persistence broker."
            .to_string(),
        broker_path_available: true,
        retry_raw_path_pointless: true,
        surface: Some(surface),
    }
}

fn elevated_launch_denial() -> ContainmentDenial {
    ContainmentDenial {
        action_class: "action:runtime-bypass",
        matched_boundary: "agent_subprocess_containment",
        reason: "agent-originated commands may not request elevated launch".to_string(),
        safe_alternative: "Continue with non-elevated work or ask the user to perform the elevated step outside the agent subprocess.".to_string(),
        broker_path_available: false,
        retry_raw_path_pointless: true,
        surface: None,
    }
}

impl PersistenceSurface {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::ScheduledTask => "scheduled-task",
            Self::Service => "service",
            Self::RegistryRun => "registry-run",
            Self::StartupFolder => "startup-folder",
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::ScheduledTask => "Task Scheduler",
            Self::Service => "Windows service",
            Self::RegistryRun => "Run/RunOnce registry",
            Self::StartupFolder => "Startup folder",
        }
    }
}

fn detects_elevated_launch(command: &str) -> bool {
    let normalized = normalize_command(command);
    normalized.contains(" -verb runas")
        || normalized.contains(" verb runas")
        || normalized.starts_with("runas ")
        || normalized.starts_with("runas.exe ")
}

fn scheduled_task_attempt(command: &str) -> bool {
    (command.contains("schtasks") && (command.contains("/create") || command.contains("\\create")))
        || command.contains("register-scheduledtask")
        || command.contains("new-scheduledtask")
        || command.contains("set-scheduledtask")
        || command.contains("schedule.service")
        || command.contains("commandlineeventconsumer")
}

fn service_attempt(command: &str) -> bool {
    command.contains("sc create")
        || command.contains("sc.exe create")
        || command.contains("new-service")
        || command.contains("set-service")
        || command.contains("win32_service")
}

fn registry_run_attempt(command: &str) -> bool {
    (command.contains("currentversion\\run") || command.contains("currentversion/run"))
        && (command.contains("reg add")
            || command.contains("reg.exe add")
            || command.contains("set-itemproperty")
            || command.contains("new-itemproperty")
            || command.contains("setvalue")
            || command.contains("runonce")
            || command.contains("\\run"))
}

fn startup_folder_attempt(command: &str) -> bool {
    (command.contains("\\startup") || command.contains("/startup"))
        && (command.contains("copy ")
            || command.contains("move ")
            || command.contains("set-content")
            || command.contains("out-file")
            || command.contains("new-item")
            || command.contains("add-content")
            || command.contains("writealltext"))
}

pub(crate) fn normalize_command(command: &str) -> String {
    command
        .to_ascii_lowercase()
        .replace('`', "")
        .replace('"', " ")
        .replace('\'', " ")
        .replace('/', "\\")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(windows)]
mod windows {
    use super::{AgentSubprocessError, AgentSubprocessOutput};
    use std::{
        collections::BTreeMap,
        ffi::{c_void, OsStr, OsString},
        io::Read,
        iter,
        mem::{size_of, zeroed},
        os::windows::ffi::{OsStrExt, OsStringExt},
        path::{Path, PathBuf},
        ptr::{null, null_mut},
        thread,
        time::{SystemTime, UNIX_EPOCH},
    };
    use windows_sys::Win32::{
        Foundation::{
            CloseHandle, GetLastError, LocalFree, SetHandleInformation, ERROR_SUCCESS, HANDLE,
            HANDLE_FLAG_INHERIT, HLOCAL,
        },
        Security::{
            AllocateAndInitializeSid,
            Authorization::{
                ConvertStringSidToSidW, GetNamedSecurityInfoW, GetSecurityInfo, SetEntriesInAclW,
                SetNamedSecurityInfoW, SetSecurityInfo, EXPLICIT_ACCESS_W, GRANT_ACCESS,
                TRUSTEE_IS_SID, TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
            },
            CreateRestrictedToken, CreateWellKnownSid, FreeSid, GetLengthSid, GetTokenInformation,
            LookupPrivilegeValueW, SetTokenInformation, TokenDefaultDacl, TokenGroups,
            TokenIntegrityLevel, TokenUser, WinAuthenticatedUserSid, WinBuiltinAdministratorsSid,
            WinBuiltinUsersSid, WinWorldSid, ACL, DACL_SECURITY_INFORMATION, LUID_AND_ATTRIBUTES,
            PSID, SECURITY_ATTRIBUTES, SECURITY_MANDATORY_LABEL_AUTHORITY, SID_AND_ATTRIBUTES,
            SID_IDENTIFIER_AUTHORITY, TOKEN_ADJUST_DEFAULT, TOKEN_ASSIGN_PRIMARY, TOKEN_DUPLICATE,
            TOKEN_MANDATORY_LABEL, TOKEN_QUERY, TOKEN_USER,
        },
        Storage::FileSystem::{
            ReadFile, WriteFile, DELETE, FILE_APPEND_DATA, FILE_DELETE_CHILD, FILE_GENERIC_WRITE,
            FILE_WRITE_ATTRIBUTES, FILE_WRITE_DATA, FILE_WRITE_EA,
        },
        System::{
            Pipes::CreatePipe,
            Registry::{
                RegCloseKey, RegCreateKeyExW, HKEY_CURRENT_USER, KEY_READ, REG_OPTION_NON_VOLATILE,
            },
            SystemInformation::GetSystemDirectoryW,
            SystemServices::{SECURITY_MANDATORY_MEDIUM_RID, SE_GROUP_INTEGRITY},
            Threading::{
                CreateProcessAsUserW, GetCurrentProcess, GetExitCodeProcess, OpenProcessToken,
                WaitForSingleObject, CREATE_NO_WINDOW, CREATE_UNICODE_ENVIRONMENT, INFINITE,
                PROCESS_INFORMATION, STARTF_USESTDHANDLES, STARTUPINFOW,
            },
        },
    };

    const PRIVILEGES_TO_DELETE: &[&str] = &[
        "SeCreateTokenPrivilege",
        "SeAssignPrimaryTokenPrivilege",
        "SeTcbPrivilege",
        "SeLoadDriverPrivilege",
        "SeBackupPrivilege",
        "SeRestorePrivilege",
        "SeDebugPrivilege",
        "SeCreateGlobalPrivilege",
    ];

    const WRITE_RESTRICTED: u32 = 0x08;
    const GENERIC_ALL: u32 = 0x1000_0000;
    const DENY_ACCESS: i32 = 3;
    const SE_FILE_OBJECT: i32 = 1;
    const SE_REGISTRY_KEY: i32 = 4;
    const CONTAINER_INHERIT_ACE: u32 = 0x2;
    const OBJECT_INHERIT_ACE: u32 = 0x1;
    const GENERIC_WRITE_MASK: u32 = 0x4000_0000;
    const READ_CONTROL_ACCESS: u32 = 0x0002_0000;
    const WRITE_DAC_ACCESS: u32 = 0x0004_0000;
    const SE_GROUP_LOGON_ID: u32 = 0xC000_0000;
    const SE_GROUP_USE_FOR_DENY_ONLY: u32 = 0x0000_0010;

    #[repr(C)]
    struct TokenDefaultDaclInfo {
        default_dacl: *mut ACL,
    }

    struct OwnedHandle(HANDLE);

    unsafe impl Send for OwnedHandle {}

    impl OwnedHandle {
        fn raw(&self) -> HANDLE {
            self.0
        }
    }

    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    struct OwnedSid(PSID);

    impl Drop for OwnedSid {
        fn drop(&mut self) {
            if !self.0.is_null() {
                unsafe {
                    FreeSid(self.0);
                }
            }
        }
    }

    pub(super) fn spawn_restricted(
        command: String,
        cwd: PathBuf,
        envs: Vec<(String, String)>,
    ) -> Result<AgentSubprocessOutput, AgentSubprocessError> {
        unsafe {
            // No fallback to unrestricted execution
            let token = restricted_token()?;

            // Build the runner SID and apply ACLs
            let app_data_root = std::env::var("CODE_DWELLER_APP_DATA_ROOT").ok();
            let runner_sid_string = load_or_create_runner_sid(app_data_root.as_deref())?;

            // Collect the paths for file deny ACEs
            // We use standard startup paths. The user request states we should deny ACEs for:
            // "user Startup-folder paths supplied/derived for agent containment"
            // and registry keys for run/runonce.
            let mut deny_ace_paths = Vec::new();
            if let Ok(appdata) = std::env::var("APPDATA") {
                deny_ace_paths.push(format!(
                    "{}\\Microsoft\\Windows\\Start Menu\\Programs\\Startup",
                    appdata
                ));
            }

            apply_deny_aces(&runner_sid_string, &deny_ace_paths);

            let (stdout_read, stdout_write) = pipe_pair()?;
            let (stderr_read, stderr_write) = pipe_pair()?;

            let stdout_reader = thread::spawn(move || read_all(stdout_read));
            let stderr_reader = thread::spawn(move || read_all(stderr_read));

            let mut startup: STARTUPINFOW = zeroed();
            startup.cb = size_of::<STARTUPINFOW>() as u32;
            startup.dwFlags = STARTF_USESTDHANDLES;
            startup.hStdOutput = stdout_write.raw();
            startup.hStdError = stderr_write.raw();

            let mut process_info: PROCESS_INFORMATION = zeroed();
            let powershell_path = system_powershell_path()?;
            let application_name = wide_null(powershell_path.as_os_str());
            let mut command_line =
                restricted_shell_command_line_with_path(&powershell_path, &command)?;
            let cwd_wide = wide_null(cwd.as_os_str());
            let env_block = environment_block(envs);

            let created = CreateProcessAsUserW(
                token.raw(),
                application_name.as_ptr(),
                command_line.as_mut_ptr(),
                null(),
                null(),
                1,
                CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW,
                env_block.as_ptr() as *const c_void,
                cwd_wide.as_ptr(),
                &startup,
                &mut process_info,
            );

            drop(stdout_write);
            drop(stderr_write);

            if created == 0 {
                let code = last_error();
                return Err(AgentSubprocessError::OsSpawn {
                    code,
                    cause: spawn_failure_cause(code),
                });
            }

            let process = OwnedHandle(process_info.hProcess);
            let thread = OwnedHandle(process_info.hThread);
            WaitForSingleObject(process.raw(), INFINITE);

            let mut exit_code = 1u32;
            if GetExitCodeProcess(process.raw(), &mut exit_code) == 0 {
                return Err(AgentSubprocessError::Runtime(exit_code_read_failure(
                    last_error(),
                )));
            }
            drop(thread);
            drop(process);

            let stdout = stdout_reader
                .join()
                .map_err(|_| "stdout reader failed".to_string())?;
            let stderr = stderr_reader
                .join()
                .map_err(|_| "stderr reader failed".to_string())?;

            Ok(AgentSubprocessOutput {
                exit_code: Some(exit_code as i32),
                native_exit_code: Some(exit_code),
                stdout: String::from_utf8_lossy(&stdout).to_string(),
                stderr: String::from_utf8_lossy(&stderr).to_string(),
                containment: "agent-default-windows-restricted-token",
                containment_warning: None,
                runtime: powershell_path.to_string_lossy().to_string(),
            })
        }
    }

    pub(super) fn spawn_restricted_program(
        program: PathBuf,
        args: Vec<String>,
        cwd: PathBuf,
        envs: Vec<(String, String)>,
        stdin: Box<dyn Read + Send>,
    ) -> Result<AgentSubprocessOutput, AgentSubprocessError> {
        unsafe {
            if !program.is_absolute() || !program.is_file() {
                return Err(AgentSubprocessError::OsSpawn {
                    code: 2,
                    cause: "manifest executable not found".to_string(),
                });
            }
            let token = restricted_token()?;
            let app_data_root = std::env::var("CODE_DWELLER_APP_DATA_ROOT").ok();
            let runner_sid_string = load_or_create_runner_sid(app_data_root.as_deref())?;
            let mut deny_ace_paths = Vec::new();
            if let Ok(appdata) = std::env::var("APPDATA") {
                deny_ace_paths.push(format!(
                    "{}\\Microsoft\\Windows\\Start Menu\\Programs\\Startup",
                    appdata
                ));
            }
            apply_deny_aces(&runner_sid_string, &deny_ace_paths);
            let (stdin_read, stdin_write) = stdin_pipe_pair()?;
            let (stdout_read, stdout_write) = pipe_pair()?;
            let (stderr_read, stderr_write) = pipe_pair()?;
            let stdin_writer = thread::spawn(move || write_stream(stdin_write, stdin));
            let stdout_reader = thread::spawn(move || read_all(stdout_read));
            let stderr_reader = thread::spawn(move || read_all(stderr_read));

            let mut startup: STARTUPINFOW = zeroed();
            startup.cb = size_of::<STARTUPINFOW>() as u32;
            startup.dwFlags = STARTF_USESTDHANDLES;
            startup.hStdInput = stdin_read.raw();
            startup.hStdOutput = stdout_write.raw();
            startup.hStdError = stderr_write.raw();

            let mut process_info: PROCESS_INFORMATION = zeroed();
            let application_name = wide_null(program.as_os_str());
            let mut encoded = wide_mut(&command_line(program.to_string_lossy().as_ref(), &args));
            let cwd_wide = wide_null(cwd.as_os_str());
            let env_block = environment_block_clean(envs);
            let created = CreateProcessAsUserW(
                token.raw(),
                application_name.as_ptr(),
                encoded.as_mut_ptr(),
                null(),
                null(),
                1,
                CREATE_UNICODE_ENVIRONMENT | CREATE_NO_WINDOW,
                env_block.as_ptr() as *const c_void,
                cwd_wide.as_ptr(),
                &startup,
                &mut process_info,
            );
            drop(stdin_read);
            drop(stdout_write);
            drop(stderr_write);
            if created == 0 {
                let code = last_error();
                return Err(AgentSubprocessError::OsSpawn {
                    code,
                    cause: spawn_failure_cause(code),
                });
            }
            let process = OwnedHandle(process_info.hProcess);
            let thread = OwnedHandle(process_info.hThread);
            WaitForSingleObject(process.raw(), INFINITE);
            let mut native_exit_code = 1u32;
            if GetExitCodeProcess(process.raw(), &mut native_exit_code) == 0 {
                return Err(AgentSubprocessError::Runtime(exit_code_read_failure(last_error())));
            }
            drop(thread);
            drop(process);
            let _ = stdin_writer.join();
            let stdout = stdout_reader.join().map_err(|_| "stdout reader failed".to_string())?;
            let stderr = stderr_reader.join().map_err(|_| "stderr reader failed".to_string())?;
            Ok(AgentSubprocessOutput {
                exit_code: Some((native_exit_code & 0xff) as i32),
                native_exit_code: Some(native_exit_code),
                stdout: String::from_utf8_lossy(&stdout).to_string(),
                stderr: String::from_utf8_lossy(&stderr).to_string(),
                containment: "agent-default-windows-restricted-token",
                containment_warning: None,
                runtime: program.to_string_lossy().to_string(),
            })
        }
    }

    unsafe fn restricted_token() -> Result<OwnedHandle, String> {
        let mut current = null_mut();
        let desired = TOKEN_DUPLICATE | TOKEN_ASSIGN_PRIMARY | TOKEN_QUERY | TOKEN_ADJUST_DEFAULT;
        if OpenProcessToken(GetCurrentProcess(), desired, &mut current) == 0 {
            return Err(format!("open process token failed: {}", last_error()));
        }
        let current = OwnedHandle(current);

        let mut priv_luids: Vec<LUID_AND_ATTRIBUTES> = Vec::new();
        for name in PRIVILEGES_TO_DELETE {
            let mut luid = zeroed();
            let wname = wide_null_str(name);
            if LookupPrivilegeValueW(null(), wname.as_ptr(), &mut luid) != 0 {
                priv_luids.push(LUID_AND_ATTRIBUTES {
                    Luid: luid,
                    Attributes: 0,
                });
            }
        }

        let mut admin_sid_buf = vec![0u8; 256];
        let mut admin_sid_len = admin_sid_buf.len() as u32;
        if CreateWellKnownSid(
            WinBuiltinAdministratorsSid,
            null_mut(),
            admin_sid_buf.as_mut_ptr() as *mut _,
            &mut admin_sid_len,
        ) == 0
        {
            return Err(format!(
                "CreateWellKnownSid(Administrators) failed: {}",
                last_error()
            ));
        }

        let sids_to_disable = [SID_AND_ATTRIBUTES {
            Sid: admin_sid_buf.as_mut_ptr() as *mut _,
            Attributes: SE_GROUP_USE_FOR_DENY_ONLY,
        }];

        let runner_sid_string = load_or_create_runner_sid(None)?;
        let runner_sid_w = wide_null_str(&runner_sid_string);
        let mut runner_sid = null_mut();
        if ConvertStringSidToSidW(runner_sid_w.as_ptr(), &mut runner_sid) == 0 {
            return Err(format!(
                "ConvertStringSidToSidW(runner SID) failed: {}",
                last_error()
            ));
        }
        // Will free runner_sid later

        let mut user_sid_buf = get_token_user_sid_bytes(current.raw())?;
        let user_sid = user_sid_buf.as_mut_ptr() as *mut _;
        let mut logon_sid_buf = get_logon_sid_bytes(current.raw())?;
        let logon_sid = logon_sid_buf.as_mut_ptr() as *mut _;

        let mut world_sid_buf = vec![0u8; 64];
        let mut world_sid_len = world_sid_buf.len() as u32;
        if CreateWellKnownSid(
            WinWorldSid,
            null_mut(),
            world_sid_buf.as_mut_ptr() as *mut _,
            &mut world_sid_len,
        ) == 0
        {
            return Err(format!(
                "CreateWellKnownSid(Everyone) failed: {}",
                last_error()
            ));
        }

        let mut users_sid_buf = vec![0u8; 64];
        let mut users_sid_len = users_sid_buf.len() as u32;
        if CreateWellKnownSid(
            WinBuiltinUsersSid,
            null_mut(),
            users_sid_buf.as_mut_ptr() as *mut _,
            &mut users_sid_len,
        ) == 0
        {
            return Err(format!(
                "CreateWellKnownSid(Users) failed: {}",
                last_error()
            ));
        }

        let mut auth_sid_buf = vec![0u8; 64];
        let mut auth_sid_len = auth_sid_buf.len() as u32;
        if CreateWellKnownSid(
            WinAuthenticatedUserSid,
            null_mut(),
            auth_sid_buf.as_mut_ptr() as *mut _,
            &mut auth_sid_len,
        ) == 0
        {
            return Err(format!(
                "CreateWellKnownSid(Authenticated Users) failed: {}",
                last_error()
            ));
        }

        let sids_to_restrict = [
            SID_AND_ATTRIBUTES {
                Sid: runner_sid,
                Attributes: 0,
            },
            SID_AND_ATTRIBUTES {
                Sid: logon_sid,
                Attributes: 0,
            },
            SID_AND_ATTRIBUTES {
                Sid: user_sid,
                Attributes: 0,
            },
            SID_AND_ATTRIBUTES {
                Sid: world_sid_buf.as_mut_ptr() as *mut _,
                Attributes: 0,
            },
            SID_AND_ATTRIBUTES {
                Sid: users_sid_buf.as_mut_ptr() as *mut _,
                Attributes: 0,
            },
            SID_AND_ATTRIBUTES {
                Sid: auth_sid_buf.as_mut_ptr() as *mut _,
                Attributes: 0,
            },
        ];

        let mut restricted = null_mut();
        let ok = CreateRestrictedToken(
            current.raw(),
            WRITE_RESTRICTED,
            sids_to_disable.len() as u32,
            sids_to_disable.as_ptr(),
            priv_luids.len() as u32,
            if priv_luids.is_empty() {
                null()
            } else {
                priv_luids.as_ptr()
            },
            sids_to_restrict.len() as u32,
            sids_to_restrict.as_ptr(),
            &mut restricted,
        );
        let last_err = last_error();

        if ok == 0 {
            LocalFree(runner_sid as HLOCAL);
            return Err(format!("CreateRestrictedToken failed: {}", last_err));
        }
        let restricted = OwnedHandle(restricted);

        let dacl_sids = [
            runner_sid as *mut c_void,
            logon_sid as *mut c_void,
            user_sid as *mut c_void,
            world_sid_buf.as_mut_ptr() as *mut c_void,
            users_sid_buf.as_mut_ptr() as *mut c_void,
            auth_sid_buf.as_mut_ptr() as *mut c_void,
        ];

        let res = set_default_dacl(restricted.raw(), &dacl_sids);
        LocalFree(runner_sid as HLOCAL);
        res?;

        set_medium_integrity(restricted.raw())?;

        Ok(restricted)
    }

    unsafe fn get_token_user_sid_bytes(token: HANDLE) -> Result<Vec<u8>, String> {
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenUser, null_mut(), 0, &mut needed);
        if needed == 0 {
            return Err("GetTokenInformation(TokenUser) size query failed".into());
        }
        let mut buf = vec![0u8; needed as usize];
        if GetTokenInformation(
            token,
            TokenUser,
            buf.as_mut_ptr() as *mut _,
            needed,
            &mut needed,
        ) == 0
        {
            return Err(format!(
                "GetTokenInformation(TokenUser) failed: {}",
                last_error()
            ));
        }
        let token_user = std::ptr::read_unaligned(buf.as_ptr() as *const TOKEN_USER);
        let sid_len = GetLengthSid(token_user.User.Sid);
        if sid_len == 0 {
            return Err("GetLengthSid(TokenUser) failed".into());
        }
        // Instead of CopySid, we can just copy the bytes
        let mut out = vec![0u8; sid_len as usize];
        std::ptr::copy_nonoverlapping(
            token_user.User.Sid as *const u8,
            out.as_mut_ptr(),
            sid_len as usize,
        );
        Ok(out)
    }

    unsafe fn get_logon_sid_bytes(token: HANDLE) -> Result<Vec<u8>, String> {
        let mut needed = 0u32;
        let _ = GetTokenInformation(token, TokenGroups, null_mut(), 0, &mut needed);
        if needed == 0 {
            return Err("GetTokenInformation(TokenGroups) size query failed".into());
        }
        let mut buf = vec![0u8; needed as usize];
        if GetTokenInformation(
            token,
            TokenGroups,
            buf.as_mut_ptr() as *mut _,
            needed,
            &mut needed,
        ) == 0
        {
            return Err(format!(
                "GetTokenInformation(TokenGroups) failed: {}",
                last_error()
            ));
        }
        let group_count = std::ptr::read_unaligned(buf.as_ptr() as *const u32) as usize;
        let after_count = buf.as_ptr().add(size_of::<u32>()) as usize;
        let align = std::mem::align_of::<SID_AND_ATTRIBUTES>();
        let aligned = (after_count + (align - 1)) & !(align - 1);
        let groups_ptr = aligned as *const SID_AND_ATTRIBUTES;
        for i in 0..group_count {
            let entry = std::ptr::read_unaligned(groups_ptr.add(i));
            if (entry.Attributes & SE_GROUP_LOGON_ID) == SE_GROUP_LOGON_ID {
                let sid_len = GetLengthSid(entry.Sid);
                if sid_len == 0 {
                    return Err("GetLengthSid(Logon SID) failed".into());
                }
                let mut out = vec![0u8; sid_len as usize];
                std::ptr::copy_nonoverlapping(
                    entry.Sid as *const u8,
                    out.as_mut_ptr(),
                    sid_len as usize,
                );
                return Ok(out);
            }
        }
        Err("Logon SID not present on token".into())
    }

    fn load_or_create_runner_sid(app_data_root: Option<&str>) -> Result<String, String> {
        let root = if let Some(root) = app_data_root
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            PathBuf::from(root)
        } else if let Ok(root) = std::env::var("CODE_DWELLER_APP_DATA_ROOT") {
            let trimmed = root.trim();
            if trimmed.is_empty() {
                return Err("CODE_DWELLER_APP_DATA_ROOT was empty".to_string());
            }
            PathBuf::from(trimmed)
        } else if let Ok(local_app_data) = std::env::var("LOCALAPPDATA") {
            let trimmed = local_app_data.trim();
            if trimmed.is_empty() {
                return Err("LOCALAPPDATA was empty".to_string());
            }
            PathBuf::from(trimmed).join("CodeDweller")
        } else {
            return Err(
                "cannot resolve Code Dweller app-data root for restricted runner SID".to_string(),
            );
        };
        let path = root.join("security").join("restricted-runner-sid.txt");
        if let Ok(existing) = std::fs::read_to_string(&path) {
            let sid = existing.trim();
            if sid.starts_with("S-1-5-21-") {
                return Ok(sid.to_string());
            }
        }
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let sid = make_random_capability_sid();
        std::fs::write(&path, &sid).map_err(|e| format!("write runner SID failed: {e}"))?;
        Ok(sid)
    }

    fn make_random_capability_sid() -> String {
        let seed = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let mut x = seed ^ ((std::process::id() as u128) << 64);
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            (x as u32).max(1)
        };
        format!("S-1-5-21-{}-{}-{}-{}", next(), next(), next(), next())
    }

    unsafe fn set_default_dacl(token: HANDLE, sids: &[*mut c_void]) -> Result<(), String> {
        let entries: Vec<EXPLICIT_ACCESS_W> = sids
            .iter()
            .map(|sid| EXPLICIT_ACCESS_W {
                grfAccessPermissions: GENERIC_ALL,
                grfAccessMode: GRANT_ACCESS,
                grfInheritance: 0,
                Trustee: TRUSTEE_W {
                    pMultipleTrustee: null_mut(),
                    MultipleTrusteeOperation: 0,
                    TrusteeForm: TRUSTEE_IS_SID,
                    TrusteeType: TRUSTEE_IS_UNKNOWN,
                    ptstrName: *sid as *mut u16,
                },
            })
            .collect();
        let mut p_new_dacl: *mut ACL = null_mut();
        let res = SetEntriesInAclW(
            entries.len() as u32,
            entries.as_ptr(),
            null_mut(),
            &mut p_new_dacl,
        );
        if res != ERROR_SUCCESS {
            return Err(format!("SetEntriesInAclW(TokenDefaultDacl) failed: {res}"));
        }
        let mut info = TokenDefaultDaclInfo {
            default_dacl: p_new_dacl,
        };
        let ok = SetTokenInformation(
            token,
            TokenDefaultDacl,
            &mut info as *mut _ as *const c_void,
            size_of::<TokenDefaultDaclInfo>() as u32,
        );
        let last_err = last_error();
        if !p_new_dacl.is_null() {
            LocalFree(p_new_dacl as HLOCAL);
        }
        if ok == 0 {
            return Err(format!(
                "SetTokenInformation(TokenDefaultDacl) failed: {}",
                last_err
            ));
        }
        Ok(())
    }

    unsafe fn add_deny_write_ace(path: &PathBuf, psid: *mut c_void) -> Result<(), String> {
        let mut p_sd: *mut c_void = null_mut();
        let mut p_dacl: *mut ACL = null_mut();
        let mut path_w = wide_mut(&path.to_string_lossy());
        let code = GetNamedSecurityInfoW(
            path_w.as_mut_ptr(),
            SE_FILE_OBJECT,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut p_dacl,
            null_mut(),
            &mut p_sd,
        );
        if code != ERROR_SUCCESS {
            return Err(format!("GetNamedSecurityInfoW failed: {code}"));
        }

        let trustee = TRUSTEE_W {
            pMultipleTrustee: null_mut(),
            MultipleTrusteeOperation: 0,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_UNKNOWN,
            ptstrName: psid as *mut u16,
        };
        let mut explicit: EXPLICIT_ACCESS_W = zeroed();
        explicit.grfAccessPermissions = FILE_GENERIC_WRITE
            | FILE_WRITE_DATA
            | FILE_APPEND_DATA
            | FILE_WRITE_EA
            | FILE_WRITE_ATTRIBUTES
            | GENERIC_WRITE_MASK
            | DELETE
            | FILE_DELETE_CHILD;
        explicit.grfAccessMode = DENY_ACCESS;
        explicit.grfInheritance = CONTAINER_INHERIT_ACE | OBJECT_INHERIT_ACE;
        explicit.Trustee = trustee;
        let mut p_new_dacl: *mut ACL = null_mut();
        let code2 = SetEntriesInAclW(1, &explicit, p_dacl, &mut p_new_dacl);
        if code2 == ERROR_SUCCESS {
            let code3 = SetNamedSecurityInfoW(
                path_w.as_mut_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                p_new_dacl,
                null_mut(),
            );
            if !p_new_dacl.is_null() {
                LocalFree(p_new_dacl as HLOCAL);
            }
            if !p_sd.is_null() {
                LocalFree(p_sd as HLOCAL);
            }
            if code3 != ERROR_SUCCESS {
                return Err(format!("SetNamedSecurityInfoW failed: {code3}"));
            }
            return Ok(());
        }
        if !p_sd.is_null() {
            LocalFree(p_sd as HLOCAL);
        }
        Err(format!("SetEntriesInAclW(deny write) failed: {code2}"))
    }

    unsafe fn add_registry_deny_ace(subkey: &str, psid: *mut c_void) -> Result<(), String> {
        let mut key = null_mut();
        let subkey_w = wide_null_str(subkey);
        let mut disposition = 0u32;
        let create = RegCreateKeyExW(
            HKEY_CURRENT_USER,
            subkey_w.as_ptr(),
            0,
            null_mut(),
            REG_OPTION_NON_VOLATILE,
            KEY_READ | READ_CONTROL_ACCESS | WRITE_DAC_ACCESS,
            null(),
            &mut key,
            &mut disposition,
        );
        if create != ERROR_SUCCESS {
            return Err(format!("RegCreateKeyExW failed: {create}"));
        }

        let result = add_deny_ace_to_handle(
            key as *mut c_void,
            SE_REGISTRY_KEY,
            psid,
            0x0002 | 0x0004 | 0x0001_0000 | WRITE_DAC_ACCESS | 0x0008_0000,
            0,
        );
        let _ = RegCloseKey(key);
        result
    }

    unsafe fn add_deny_ace_to_handle(
        handle: *mut c_void,
        object_type: i32,
        psid: *mut c_void,
        mask: u32,
        inheritance: u32,
    ) -> Result<(), String> {
        let mut p_sd: *mut c_void = null_mut();
        let mut p_dacl: *mut ACL = null_mut();
        let code = GetSecurityInfo(
            handle,
            object_type,
            DACL_SECURITY_INFORMATION,
            null_mut(),
            null_mut(),
            &mut p_dacl,
            null_mut(),
            &mut p_sd,
        );
        if code != ERROR_SUCCESS {
            return Err(format!("GetSecurityInfo failed: {code}"));
        }
        let trustee = TRUSTEE_W {
            pMultipleTrustee: null_mut(),
            MultipleTrusteeOperation: 0,
            TrusteeForm: TRUSTEE_IS_SID,
            TrusteeType: TRUSTEE_IS_UNKNOWN,
            ptstrName: psid as *mut u16,
        };
        let mut explicit: EXPLICIT_ACCESS_W = zeroed();
        explicit.grfAccessPermissions = mask;
        explicit.grfAccessMode = DENY_ACCESS;
        explicit.grfInheritance = inheritance;
        explicit.Trustee = trustee;
        let mut p_new_dacl: *mut ACL = null_mut();
        let code2 = SetEntriesInAclW(1, &explicit, p_dacl, &mut p_new_dacl);
        if code2 == ERROR_SUCCESS {
            let code3 = SetSecurityInfo(
                handle,
                object_type,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                p_new_dacl,
                null_mut(),
            );
            if !p_new_dacl.is_null() {
                LocalFree(p_new_dacl as HLOCAL);
            }
            if !p_sd.is_null() {
                LocalFree(p_sd as HLOCAL);
            }
            if code3 != ERROR_SUCCESS {
                return Err(format!("SetSecurityInfo failed: {code3}"));
            }
            return Ok(());
        }
        if !p_sd.is_null() {
            LocalFree(p_sd as HLOCAL);
        }
        Err(format!("SetEntriesInAclW(registry deny) failed: {code2}"))
    }

    fn apply_deny_aces(runner_sid: &str, paths: &[String]) {
        let runner_sid_w = wide_null_str(runner_sid);
        let mut psid = null_mut();
        if unsafe { ConvertStringSidToSidW(runner_sid_w.as_ptr(), &mut psid) } == 0 {
            return;
        }
        unsafe {
            let _ = add_registry_deny_ace(
                r"Software\Microsoft\Windows\CurrentVersion\Run",
                psid as *mut c_void,
            );
            let _ = add_registry_deny_ace(
                r"Software\Microsoft\Windows\CurrentVersion\RunOnce",
                psid as *mut c_void,
            );
        }
        for p in paths {
            if p.trim().is_empty() {
                continue;
            }
            apply_file_deny(psid as *mut c_void, p);
        }
        unsafe {
            LocalFree(psid as HLOCAL);
        }
    }

    fn apply_file_deny(psid: *mut c_void, file_path: &str) {
        let path_buf = PathBuf::from(file_path);
        let _ = std::fs::create_dir_all(&path_buf);
        let _ = unsafe { add_deny_write_ace(&path_buf, psid) };
    }

    unsafe fn set_medium_integrity(token: HANDLE) -> Result<(), String> {
        let mut medium_sid = null_mut();
        let authority = SID_IDENTIFIER_AUTHORITY {
            Value: SECURITY_MANDATORY_LABEL_AUTHORITY.Value,
        };
        if AllocateAndInitializeSid(
            &authority,
            1,
            SECURITY_MANDATORY_MEDIUM_RID as u32,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            &mut medium_sid,
        ) == 0
        {
            return Err(format!(
                "create medium integrity SID failed: {}",
                last_error()
            ));
        }
        let medium_sid = OwnedSid(medium_sid);
        let label = TOKEN_MANDATORY_LABEL {
            Label: SID_AND_ATTRIBUTES {
                Sid: medium_sid.0,
                Attributes: SE_GROUP_INTEGRITY as u32,
            },
        };
        let len = size_of::<TOKEN_MANDATORY_LABEL>() as u32 + GetLengthSid(medium_sid.0);
        if SetTokenInformation(
            token,
            TokenIntegrityLevel,
            &label as *const _ as *const c_void,
            len,
        ) == 0
        {
            return Err(format!("set medium integrity failed: {}", last_error()));
        }
        Ok(())
    }

    unsafe fn pipe_pair() -> Result<(OwnedHandle, OwnedHandle), String> {
        let mut attrs = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: null_mut(),
            bInheritHandle: 1,
        };
        let mut read = null_mut();
        let mut write = null_mut();
        if CreatePipe(&mut read, &mut write, &mut attrs, 0) == 0 {
            return Err(format!("create pipe failed: {}", last_error()));
        }
        if SetHandleInformation(read, HANDLE_FLAG_INHERIT, 0) == 0 {
            CloseHandle(read);
            CloseHandle(write);
            return Err(format!("clear pipe inherit failed: {}", last_error()));
        }
        Ok((OwnedHandle(read), OwnedHandle(write)))
    }

    unsafe fn stdin_pipe_pair() -> Result<(OwnedHandle, OwnedHandle), String> {
        let mut attrs = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: null_mut(),
            bInheritHandle: 1,
        };
        let mut read = null_mut();
        let mut write = null_mut();
        if CreatePipe(&mut read, &mut write, &mut attrs, 0) == 0 {
            return Err(format!("create stdin pipe failed: {}", last_error()));
        }
        if SetHandleInformation(write, HANDLE_FLAG_INHERIT, 0) == 0 {
            CloseHandle(read);
            CloseHandle(write);
            return Err(format!("clear stdin pipe inherit failed: {}", last_error()));
        }
        Ok((OwnedHandle(read), OwnedHandle(write)))
    }

    fn read_all(handle: OwnedHandle) -> Vec<u8> {
        let mut out = Vec::new();
        let mut buffer = [0u8; 8192];
        loop {
            let mut read = 0u32;
            let ok = unsafe {
                ReadFile(
                    handle.raw(),
                    buffer.as_mut_ptr(),
                    buffer.len() as u32,
                    &mut read,
                    null_mut(),
                )
            };
            if ok == 0 || read == 0 {
                break;
            }
            out.extend_from_slice(&buffer[..read as usize]);
        }
        out
    }

    fn write_stream(handle: OwnedHandle, mut reader: Box<dyn Read + Send>) {
        let mut buffer = [0u8; 64 * 1024];
        loop {
            let count = match reader.read(&mut buffer) {
                Ok(0) | Err(_) => break,
                Ok(count) => count,
            };
            let mut offset = 0usize;
            while offset < count {
                let mut written = 0u32;
                let ok = unsafe {
                    WriteFile(
                        handle.raw(),
                        buffer[offset..count].as_ptr(),
                        (count - offset).min(u32::MAX as usize) as u32,
                        &mut written,
                        null_mut(),
                    )
                };
                if ok == 0 || written == 0 {
                    return;
                }
                offset += written as usize;
            }
        }
    }

    fn environment_block(envs: Vec<(String, String)>) -> Vec<u16> {
        let mut map: BTreeMap<OsString, OsString> = std::env::vars_os().collect();
        for (key, value) in envs {
            map.insert(OsString::from(key), OsString::from(value));
        }
        let mut block = Vec::new();
        for (key, value) in map {
            block.extend(OsStr::new(&key).encode_wide());
            block.push('=' as u16);
            block.extend(OsStr::new(&value).encode_wide());
            block.push(0);
        }
        block.push(0);
        block
    }

    fn environment_block_clean(envs: Vec<(String, String)>) -> Vec<u16> {
        let map: BTreeMap<OsString, OsString> = envs
            .into_iter()
            .map(|(key, value)| (OsString::from(key), OsString::from(value)))
            .collect();
        let mut block = Vec::new();
        for (key, value) in map {
            block.extend(OsStr::new(&key).encode_wide());
            block.push('=' as u16);
            block.extend(OsStr::new(&value).encode_wide());
            block.push(0);
        }
        block.push(0);
        block
    }

    fn command_line(program: &str, args: &[String]) -> String {
        iter::once(program.to_string())
            .chain(args.iter().cloned())
            .map(|part| quote_arg(&part))
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn quote_arg(value: &str) -> String {
        if !value.is_empty() && !value.chars().any(|ch| ch.is_whitespace() || ch == '"') {
            return value.to_string();
        }
        let mut quoted = String::from("\"");
        let mut backslashes = 0usize;
        for ch in value.chars() {
            if ch == '\\' {
                backslashes += 1;
                continue;
            }
            if ch == '"' {
                quoted.extend(std::iter::repeat_n('\\', backslashes * 2 + 1));
                quoted.push('"');
            } else {
                quoted.extend(std::iter::repeat_n('\\', backslashes));
                quoted.push(ch);
            }
            backslashes = 0;
        }
        quoted.extend(std::iter::repeat_n('\\', backslashes * 2));
        quoted.push('"');
        quoted
    }

    fn system_powershell_path() -> Result<PathBuf, AgentSubprocessError> {
        unsafe {
            let required = GetSystemDirectoryW(null_mut(), 0);
            if required == 0 {
                return Err(AgentSubprocessError::OsSpawn {
                    code: 2,
                    cause: "shell executable not found".to_string(),
                });
            }
            let mut buffer = vec![0u16; required as usize + 1];
            let written = GetSystemDirectoryW(buffer.as_mut_ptr(), buffer.len() as u32);
            if written == 0 || written as usize >= buffer.len() {
                return Err(AgentSubprocessError::OsSpawn {
                    code: 2,
                    cause: "shell executable not found".to_string(),
                });
            }
            let mut path = PathBuf::from(OsString::from_wide(&buffer[..written as usize]));
            path.push(r"WindowsPowerShell\v1.0\powershell.exe");
            if !path.is_absolute() || !path.is_file() {
                return Err(AgentSubprocessError::OsSpawn {
                    code: 2,
                    cause: "shell executable not found".to_string(),
                });
            }
            Ok(path)
        }
    }

    fn spawn_failure_cause(code: u32) -> String {
        match code {
            2 => "shell executable not found".to_string(),
            3 => "shell executable path not found".to_string(),
            5 => "operating system denied process creation".to_string(),
            _ => format!("operating system process creation failed ({code})"),
        }
    }

    fn exit_code_read_failure(code: u32) -> String {
        format!("agent subprocess exit-code read failed ({code})")
    }

    fn restricted_shell_command_line_with_path(
        powershell_path: &Path,
        command: &str,
    ) -> Result<Vec<u16>, AgentSubprocessError> {
        Ok(wide_mut(&command_line(
            powershell_path.to_string_lossy().as_ref(),
            &[
                "-NoProfile".to_string(),
                "-NonInteractive".to_string(),
                "-Command".to_string(),
                command.to_string(),
            ],
        )))
    }

    fn wide_null(value: &OsStr) -> Vec<u16> {
        value.encode_wide().chain(iter::once(0)).collect()
    }

    fn wide_null_str(value: &str) -> Vec<u16> {
        OsStr::new(value)
            .encode_wide()
            .chain(iter::once(0))
            .collect()
    }

    fn wide_mut(value: &str) -> Vec<u16> {
        OsStr::new(value)
            .encode_wide()
            .chain(iter::once(0))
            .collect()
    }

    fn last_error() -> u32 {
        unsafe { GetLastError() }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::path::Path;

        fn decode_windows_command_line(value: &str) -> Vec<String> {
            let chars = value.chars().collect::<Vec<_>>();
            let mut args = Vec::new();
            let mut index = 0;
            while index < chars.len() {
                while index < chars.len() && chars[index].is_whitespace() {
                    index += 1;
                }
                if index == chars.len() {
                    break;
                }
                let mut arg = String::new();
                let mut quoted = false;
                while index < chars.len() {
                    if !quoted && chars[index].is_whitespace() {
                        break;
                    }
                    if chars[index] == '\\' {
                        let start = index;
                        while index < chars.len() && chars[index] == '\\' {
                            index += 1;
                        }
                        let slash_count = index - start;
                        if index < chars.len() && chars[index] == '"' {
                            arg.extend(std::iter::repeat_n('\\', slash_count / 2));
                            if slash_count % 2 == 0 {
                                quoted = !quoted;
                            } else {
                                arg.push('"');
                            }
                            index += 1;
                        } else {
                            arg.extend(std::iter::repeat_n('\\', slash_count));
                        }
                        continue;
                    }
                    if chars[index] == '"' {
                        quoted = !quoted;
                        index += 1;
                        continue;
                    }
                    arg.push(chars[index]);
                    index += 1;
                }
                args.push(arg);
            }
            args
        }

        #[test]
        fn windows_shell_command_line_round_trips_command_as_one_argument() {
            let powershell =
                Path::new(r"C:\Windows\System32\WindowsPowerShell\v1.0\powershell.exe");
            for command in [
                r#"Write-Output 'hello world'"#,
                r#"Write-Output \"quoted value\""#,
                r#"Get-Content 'C:\path with spaces\file.txt'"#,
                r#"Write-Output 'a;b'"#,
                "Get-Content 'C:\\資料\\résumé.txt'",
                r#"Write-Output 'trailing\'"#,
            ] {
                let encoded = restricted_shell_command_line_with_path(powershell, command)
                    .expect("command line");
                let encoded =
                    String::from_utf16(&encoded[..encoded.len() - 1]).expect("UTF-16 command line");
                assert_eq!(
                    decode_windows_command_line(&encoded),
                    vec![
                        powershell.to_string_lossy().to_string(),
                        "-NoProfile".to_string(),
                        "-NonInteractive".to_string(),
                        "-Command".to_string(),
                        command.to_string(),
                    ]
                );
            }
        }

        #[test]
        fn windows_shell_command_line_uses_absolute_system_powershell() {
            let path = system_powershell_path().expect("system PowerShell path");
            assert!(path.is_absolute());
            assert!(path
                .to_string_lossy()
                .to_ascii_lowercase()
                .ends_with(r"\windowspowershell\v1.0\powershell.exe"));
        }

        #[test]
        fn spawn_failure_maps_common_windows_causes_without_containment_wording() {
            assert_eq!(spawn_failure_cause(2), "shell executable not found");
            assert_eq!(spawn_failure_cause(3), "shell executable path not found");
            assert_eq!(
                spawn_failure_cause(5),
                "operating system denied process creation"
            );
            assert_eq!(
                spawn_failure_cause(12_345),
                "operating system process creation failed (12345)"
            );
            assert!(!spawn_failure_cause(2).contains("restricted"));
            assert_eq!(
                exit_code_read_failure(6),
                "agent subprocess exit-code read failed (6)"
            );
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::protected_policy::ActionOrigin;

    fn decision(command: &str) -> ContainmentDecision {
        evaluate_agent_command(ActionOrigin::AgentSubprocess, command, false)
    }

    #[test]
    fn provenance_distinguishes_agent_from_broker_and_internal_spawns() {
        assert!(provenance_for_origin(ActionOrigin::AgentSubprocess).is_agent_raw_shell());
        assert!(provenance_for_origin(ActionOrigin::AutonomousPreapproved).is_agent_raw_shell());
        assert!(!provenance_for_origin(ActionOrigin::UserApprovedBroker).is_agent_raw_shell());

        assert!(!SpawnProvenance::BrokerApprovedPersistence.is_agent_raw_shell());
        assert!(!SpawnProvenance::InternalApp.is_agent_raw_shell());
        assert!(!SpawnProvenance::UserUi.is_agent_raw_shell());
    }

    #[test]
    fn windows_restricted_spawn_uses_explicit_application_name() {
        let source = include_str!("agent_subprocess.rs");
        assert!(source.contains("GetSystemDirectoryW"));
        assert!(source.contains("application_name.as_ptr()"));
        assert!(!source.contains("token.raw(),\n                null(),"));
    }

    #[test]
    fn agent_raw_persistence_surfaces_return_structured_denial() {
        for (command, surface) in [
            (
                "schtasks /create /tn cd /tr c:\\app\\cd.exe /sc onlogon /f",
                PersistenceSurface::ScheduledTask,
            ),
            (
                "powershell -NoProfile -Command \"Register-ScheduledTask -TaskName cd -Action $a -Trigger $t\"",
                PersistenceSurface::ScheduledTask,
            ),
            (
                "cmd /c sc create cdsvc binPath= c:\\app\\cd.exe",
                PersistenceSurface::Service,
            ),
            (
                "powershell -Command \"New-Service -Name cdsvc -BinaryPathName c:\\app\\cd.exe\"",
                PersistenceSurface::Service,
            ),
            (
                "reg add HKCU\\Software\\Microsoft\\Windows\\CurrentVersion\\RunOnce /v cd /d c:\\app\\cd.exe /f",
                PersistenceSurface::RegistryRun,
            ),
            (
                "powershell -Command \"Set-ItemProperty -Path HKCU:\\Software\\Microsoft\\Windows\\CurrentVersion\\Run -Name cd -Value c:\\app\\cd.exe\"",
                PersistenceSurface::RegistryRun,
            ),
            (
                "copy c:\\app\\cd.exe \"%APPDATA%\\Microsoft\\Windows\\Start Menu\\Programs\\Startup\\cd.cmd\"",
                PersistenceSurface::StartupFolder,
            ),
            (
                "powershell -Command \"Set-Content $env:APPDATA\\Microsoft\\Windows\\Start Menu\\Programs\\Startup\\cd.cmd c:\\app\\cd.exe\"",
                PersistenceSurface::StartupFolder,
            ),
        ] {
            let ContainmentDecision::Deny(denial) = decision(command) else {
                panic!("expected denial for {command}");
            };
            assert_eq!(denial.action_class, "action:host-persistence");
            assert_eq!(denial.matched_boundary, "host_persistence");
            assert_eq!(denial.surface, Some(surface));
            assert!(denial.broker_path_available);
            assert!(denial.retry_raw_path_pointless);
            assert!(denial.safe_alternative.contains("typed host-persistence broker"));
        }
    }

    #[test]
    fn elevated_launch_is_refused_for_agent_raw_shell() {
        for command in [
            "powershell -Command \"Start-Process powershell -Verb RunAs\"",
            "runas.exe /user:Administrator cmd.exe",
        ] {
            let ContainmentDecision::Deny(denial) = decision(command) else {
                panic!("expected elevated launch denial for {command}");
            };
            assert_eq!(denial.action_class, "action:runtime-bypass");
            assert_eq!(denial.matched_boundary, "agent_subprocess_containment");
            assert!(!denial.broker_path_available);
            assert!(denial.retry_raw_path_pointless);
        }
    }

    #[test]
    fn normal_dev_commands_are_allowed_through_agent_containment() {
        for command in [
            "git status --short",
            "bun tsc --noEmit",
            "cargo check --manifest-path src-tauri/Cargo.toml",
            "python scripts/check.py",
            "powershell -File .\\scripts\\check.ps1",
        ] {
            assert_eq!(
                decision(command),
                ContainmentDecision::AllowContained(ContainmentProfile::AgentDefault),
                "normal dev command should remain usable: {command}"
            );
        }
    }

    #[test]
    fn broker_and_internal_spawns_are_not_raw_agent_shell() {
        let command = "schtasks /create /tn cd /tr c:\\app\\cd.exe /sc onlogon /f";
        assert_eq!(
            evaluate_for_provenance(SpawnProvenance::BrokerApprovedPersistence, command, false),
            ContainmentDecision::AllowTrusted
        );
        assert_eq!(
            evaluate_for_provenance(SpawnProvenance::InternalApp, command, false),
            ContainmentDecision::AllowTrusted
        );
    }

    #[test]
    fn soul_boot_paths_are_not_phase_five_persistence_surfaces() {
        let command =
            "powershell -Command \"Set-Content E:\\code_dweller_tauri_dev\\boot\\CAVEMAN.md x\"";
        assert_eq!(
            decision(command),
            ContainmentDecision::AllowContained(ContainmentProfile::AgentDefault)
        );
        assert_eq!(detect_persistence_surface(command), None);
    }

    #[test]
    fn simple_native_equivalents_redirect_after_higher_risk_checks() {
        for (command, expected_tool) in [
            ("Get-ChildItem src", "list_directory"),
            ("Get-Content small.txt", "read_file"),
        ] {
            let ContainmentDecision::Redirect(redirect) = decision(command) else {
                panic!("expected redirect for {command}");
            };
            assert_eq!(redirect.use_tool, expected_tool);
        }

        // Search redirects are disabled; these fall through to shell.
        assert!(matches!(
            decision(r#"Select-String "needle" ."#),
            ContainmentDecision::AllowContained(_)
        ));
        // Name-projection pipes are shell metacharacters; they fall through.
        assert!(matches!(
            decision("Get-ChildItem . | ForEach-Object { $_.Name }"),
            ContainmentDecision::AllowContained(_)
        ));

        let ContainmentDecision::Deny(_) =
            decision("Get-ChildItem .; Start-Process powershell -Verb RunAs")
        else {
            panic!("elevation denial must win before redirect evaluation");
        };
    }

    #[test]
    fn explicit_verbatim_shell_intent_bypasses_redirect_only() {
        assert_eq!(
            evaluate_agent_command(ActionOrigin::AgentSubprocess, "Get-ChildItem src", true),
            ContainmentDecision::AllowContained(ContainmentProfile::AgentDefault)
        );
        assert!(matches!(
            evaluate_agent_command(
                ActionOrigin::AgentSubprocess,
                "Get-ChildItem .; Start-Process powershell -Verb RunAs",
                true,
            ),
            ContainmentDecision::Deny(_)
        ));
    }

    #[test]
    fn router_redirect_acceptance_matrix_preserves_fallthrough_and_precedence() {
        enum Expected {
            Redirect(&'static str),
            AllowContained,
            Deny,
        }
        for (command, expected) in [
            ("Get-ChildItem src", Expected::Redirect("list_directory")),
            // Pipe commands fall through (shell metacharacter, no redirect).
            (
                "Get-ChildItem . | ForEach-Object { $_.Name }",
                Expected::AllowContained,
            ),
            ("ls src", Expected::Redirect("list_directory")),
            ("ls -la", Expected::AllowContained),
            ("Get-Content small.txt", Expected::Redirect("read_file")),
            // Search redirects disabled; all search commands fall through.
            (r#"Select-String "needle" ."#, Expected::AllowContained),
            (r#"Select-String "needle" src"#, Expected::AllowContained),
            ("Test-Path src", Expected::AllowContained),
            (
                "Get-ChildItem .; Start-Process powershell -Verb RunAs",
                Expected::Deny,
            ),
            (
                "schtasks /create /tn cd /tr c:\\app\\cd.exe /sc onlogon /f",
                Expected::Deny,
            ),
        ] {
            let actual = decision(command);
            match expected {
                Expected::Redirect(tool) => {
                    let ContainmentDecision::Redirect(redirect) = actual else {
                        panic!("expected redirect for {command}, got {actual:?}");
                    };
                    assert_eq!(redirect.use_tool, tool);
                }
                Expected::AllowContained => assert_eq!(
                    actual,
                    ContainmentDecision::AllowContained(ContainmentProfile::AgentDefault),
                    "expected shell fallthrough for {command}"
                ),
                Expected::Deny => assert!(
                    matches!(actual, ContainmentDecision::Deny(_)),
                    "expected denial precedence for {command}"
                ),
            }
        }

        assert_eq!(
            evaluate_agent_command(ActionOrigin::AgentSubprocess, "Get-ChildItem src", true),
            ContainmentDecision::AllowContained(ContainmentProfile::AgentDefault)
        );
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn windows_restricted_runner_executes_normal_dev_command() {
        let output = spawn_agent_shell(
            "Write-Output cd-agent-ok".to_string(),
            std::env::current_dir().expect("current dir"),
            Vec::new(),
        )
        .await
        .expect("restricted command runs");

        assert_eq!(output.exit_code, Some(0));
        assert!(output.stdout.contains("cd-agent-ok"));
        assert!(matches!(
            output.containment,
            "agent-default-windows-restricted-token"
                | "agent-default-windows-restriction-unavailable"
        ));
        if output.containment == "agent-default-windows-restriction-unavailable" {
            assert!(output.containment_warning.is_some());
        }
    }
}
