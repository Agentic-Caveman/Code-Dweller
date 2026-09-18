//! Process ownership and whole-tree termination for externally spawned work.
//!
//! A direct-child handle is not a process boundary: shells, build tools, and
//! scripts routinely create descendants that inherit the command's pipes. A
//! guard owns that complete tree for the lifetime of the command. On Windows
//! the tree is a Job Object; on Unix it is a dedicated process group.
//!
//! ## F3 §7 crash invariant (Windows, dedicated-user launches)
//!
//! The execution owner's named kill-on-close Job is established by
//! [`ProcessTreeGuard::create_named_job`] BEFORE any process of the launch
//! exists. The dedicated-user runner is spawned into that Job while still
//! suspended and assigned to it before resume; the runner-created target is
//! assigned to the SAME Job before its own resume. So once the durable
//! `Launching` record exists, every process that can be created before target
//! ownership is committed is already inside the host-owned kill-on-close Job.
//! Host death releases the Job's only handle, so the kernel terminates the
//! whole uncommitted launch tree. A restart can therefore prove the tree is
//! gone by probing for the named Job object and observing its absence.

use std::io;

#[cfg(windows)]
use std::os::windows::io::AsRawHandle;

pub(crate) struct ProcessTreeGuard {
    #[cfg(windows)]
    handle: windows_sys::Win32::Foundation::HANDLE,
    #[cfg(unix)]
    process_group_id: i32,
    armed: bool,
}

impl ProcessTreeGuard {
    /// Put a std process in a dedicated group before it is spawned. On
    /// Windows the caller receives a suspended process and must assign the
    /// Job Object before the guard resumes it.
    pub(crate) fn configure_std_command(
        command: &mut std::process::Command,
        creation_flags: u32,
    ) {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(
                creation_flags
                    | windows_sys::Win32::System::Threading::CREATE_SUSPENDED,
            );
        }
        #[cfg(unix)]
        {
            use std::os::unix::process::CommandExt;
            command.process_group(0);
        }
        #[cfg(not(any(windows, unix)))]
        let _ = (command, creation_flags);
    }

    /// Put a Tokio process in a dedicated group before it is spawned. On
    /// Windows the caller receives a suspended process and must assign the
    /// Job Object before the guard resumes it.
    pub(crate) fn configure_tokio_command(
        command: &mut tokio::process::Command,
        creation_flags: u32,
    ) {
        #[cfg(windows)]
        command.creation_flags(
            creation_flags
                | windows_sys::Win32::System::Threading::CREATE_SUSPENDED,
        );
        #[cfg(unix)]
        command.process_group(0);
        #[cfg(not(any(windows, unix)))]
        let _ = (command, creation_flags);
    }

    pub(crate) fn assign_std(child: &std::process::Child) -> io::Result<Self> {
        #[cfg(windows)]
        {
            let guard = Self::assign_handle(child.as_raw_handle() as _)?;
            return Self::resume_after_assignment(guard, child.id());
        }
        #[cfg(unix)]
        {
            return Self::assign_process_id(child.id());
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = child;
            Ok(Self { armed: true })
        }
    }

    pub(crate) fn assign_tokio(child: &tokio::process::Child) -> io::Result<Self> {
        #[cfg(windows)]
        {
            let process_id = child.id().ok_or_else(|| {
                io::Error::other("child process handle unavailable for job ownership")
            })?;
            let guard = Self::assign_handle(child.raw_handle().ok_or_else(|| {
                io::Error::other("child process handle unavailable for job ownership")
            })? as _)?;
            return Self::resume_after_assignment(guard, process_id);
        }
        #[cfg(unix)]
        {
            return Self::assign_process_id(child.id().ok_or_else(|| {
                io::Error::other("child process id unavailable for process-group ownership")
            })?);
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = child;
            Ok(Self { armed: true })
        }
    }

    /// Best-effort emergency cleanup for the short window before a process
    /// could be assigned to a guard. Callers still reap the direct child.
    pub(crate) fn terminate_unowned(process_id: u32) -> io::Result<()> {
        #[cfg(windows)]
        {
            let mut command = std::process::Command::new(r"C:\Windows\System32\taskkill.exe");
            crate::windows_spawn::mark_no_window(&mut command);
            let output = command
                .args(["/F", "/T", "/PID", &process_id.to_string()])
                .output()?;
            if output.status.success() {
                Ok(())
            } else {
                Err(io::Error::other(format!(
                    "taskkill failed with {}: {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr).trim()
                )))
            }
        }
        #[cfg(unix)]
        {
            unsafe extern "C" {
                #[link_name = "kill"]
                fn kill_process_group(process_group: i32, signal: i32) -> i32;
            }
            const SIGKILL_SIGNAL: i32 = 9;
            let process_group_id = i32::try_from(process_id)
                .map_err(|_| io::Error::other("process id exceeds i32"))?;
            let result = unsafe { kill_process_group(-process_group_id, SIGKILL_SIGNAL) };
            if result == 0 {
                Ok(())
            } else {
                let error = io::Error::last_os_error();
                if error.raw_os_error() == Some(3) {
                    Ok(())
                } else {
                    Err(error)
                }
            }
        }
        #[cfg(not(any(windows, unix)))]
        {
            let _ = process_id;
            Err(io::Error::other("process-tree termination is unsupported"))
        }
    }

    #[cfg(windows)]
    pub(crate) fn assign_handle(
        process: windows_sys::Win32::Foundation::HANDLE,
    ) -> io::Result<Self> {
        use windows_sys::Win32::System::JobObjects::CreateJobObjectW;

        let handle = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        if !configure_kill_on_job_close(handle) {
            let error = io::Error::last_os_error();
            unsafe { windows_sys::Win32::Foundation::CloseHandle(handle) };
            return Err(error);
        }
        let mut guard = Self {
            handle,
            armed: false,
        };
        guard.assign_process(process)?;
        Ok(guard)
    }

    /// Establish the execution owner's named kill-on-close Job BEFORE any
    /// process of the launch exists. This is the F3 §7 ownership invariant:
    /// the dedicated-user runner is spawned into this Job while still
    /// suspended (the runner spawn assigns it before resume), so every
    /// process that can be created before target ownership is committed is
    /// already inside the host-owned kill-on-close Job. Host death releases
    /// the only handle and terminates the whole uncommitted launch tree,
    /// which is exactly the evidence restart reconciliation probes for.
    /// Returns an unarmed guard; `assign_process` arms it.
    #[cfg(windows)]
    pub(crate) fn create_named_job(job_identity: &str) -> io::Result<Self> {
        use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS};
        use windows_sys::Win32::System::JobObjects::CreateJobObjectW;

        if let Err(error) = validate_job_identity(job_identity) {
            return Err(error);
        }
        let job_name = job_object_name(job_identity);
        let handle =
            unsafe { CreateJobObjectW(std::ptr::null(), job_name.as_ptr()) };
        if handle.is_null() {
            return Err(io::Error::last_os_error());
        }
        if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
            unsafe { CloseHandle(handle) };
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "durable worker job identity already exists",
            ));
        }
        if !configure_kill_on_job_close(handle) {
            let error = io::Error::last_os_error();
            unsafe { CloseHandle(handle) };
            return Err(error);
        }
        Ok(Self {
            handle,
            armed: false,
        })
    }

    /// Raw Job handle for the dedicated-user runner spawn. The caller passes
    /// this to the suspended-runner creation path, which assigns the runner
    /// to the execution owner's Job before resume.
    #[cfg(windows)]
    pub(crate) fn raw_job_handle(&self) -> windows_sys::Win32::Foundation::HANDLE {
        self.handle
    }

    /// Assign a process to a Job that was established with
    /// `create_named_job`. Used for the runner-created target: the host
    /// receives the duplicated full-access process handle and assigns the
    /// still-suspended target to the SAME execution-owner Job before its
    /// resume, so runner and target share one exact-owner Job.
    #[cfg(windows)]
    pub(crate) fn assign_process(
        &mut self,
        process: windows_sys::Win32::Foundation::HANDLE,
    ) -> io::Result<()> {
        use windows_sys::Win32::System::JobObjects::AssignProcessToJobObject;

        if unsafe { AssignProcessToJobObject(self.handle, process) } == 0 {
            return Err(io::Error::last_os_error());
        }
        self.armed = true;
        Ok(())
    }

    #[cfg(windows)]
    fn resume_after_assignment(mut guard: Self, process_id: u32) -> io::Result<Self> {
        if let Err(error) = resume_suspended_process(process_id) {
            let _ = guard.terminate();
            return Err(error);
        }
        Ok(guard)
    }

    #[cfg(unix)]
    fn assign_process_id(process_id: u32) -> io::Result<Self> {
        let process_group_id = i32::try_from(process_id)
            .map_err(|_| io::Error::other("process id exceeds i32"))?;
        Ok(Self {
            process_group_id,
            armed: true,
        })
    }

    /// The F3 §7 ownership invariant is Windows-only: it depends on a named
    /// host-owned kill-on-close Job. Non-Windows builds must fail closed
    /// rather than implying an unowned dedicated-user launch is contained.
    #[cfg(not(windows))]
    pub(crate) fn create_named_job(_job_identity: &str) -> io::Result<Self> {
        Err(io::Error::other(
            "named kill-on-close job ownership is Windows-only",
        ))
    }

    #[cfg(not(windows))]
    pub(crate) fn raw_job_handle(&self) -> *mut std::ffi::c_void {
        std::ptr::null_mut()
    }

    #[cfg(not(windows))]
    pub(crate) fn assign_process(
        &mut self,
        _process: *mut std::ffi::c_void,
    ) -> io::Result<()> {
        Err(io::Error::other(
            "named kill-on-close job ownership is Windows-only",
        ))
    }

    /// Terminate the complete owned tree and wait until the OS reports that
    /// the group/job has stopped. The direct child is still reaped by its
    /// caller, because a job/group kill is not a substitute for waiting.
    pub(crate) fn terminate(&mut self) -> io::Result<()> {
        self.terminate_with_code(1)
    }

    /// Terminate the complete owned tree with a deterministic native status
    /// where the platform supports one (Windows Job Objects).
    pub(crate) fn terminate_with_code(&mut self, exit_code: u32) -> io::Result<()> {
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
            use windows_sys::Win32::System::JobObjects::TerminateJobObject;
            use windows_sys::Win32::System::Threading::WaitForSingleObject;

            let terminated = unsafe { TerminateJobObject(self.handle, exit_code) };
            if terminated == 0 {
                return Err(io::Error::last_os_error());
            }
            let waited = unsafe { WaitForSingleObject(self.handle, 10_000) };
            if waited != WAIT_OBJECT_0 {
                return Err(io::Error::other(format!(
                    "job tree did not terminate; wait result {waited}"
                )));
            }
            self.armed = false;
            return Ok(());
        }
        #[cfg(unix)]
        {
            let _ = exit_code;
            unsafe extern "C" {
                #[link_name = "kill"]
                fn kill_process_group(process_group: i32, signal: i32) -> i32;
            }
            const SIGKILL_SIGNAL: i32 = 9;
            let result = unsafe { kill_process_group(-self.process_group_id, SIGKILL_SIGNAL) };
            if result != 0 {
                let error = io::Error::last_os_error();
                if error.raw_os_error() == Some(3) {
                    self.armed = false;
                    return Ok(());
                }
                return Err(error);
            }
            self.armed = false;
            return Ok(());
        }
        #[cfg(not(any(windows, unix)))]
        {
            Err(io::Error::other("process-tree termination is unsupported"))
        }
    }
}

#[cfg(windows)]
fn validate_job_identity(job_identity: &str) -> io::Result<()> {
    if job_identity.is_empty()
        || job_identity.len() > 160
        || job_identity.chars().any(|ch| ch == '\0' || ch == '\\' || ch == '/')
    {
        return Err(io::Error::other("invalid durable job identity"));
    }
    Ok(())
}

/// Canonical kernel name for the execution owner's kill-on-close Job. The
/// name is deterministic in the owner id, so a restart can probe for the
/// same object: its absence after a crash is proof the launch tree died
/// with the host.
#[cfg(windows)]
fn job_object_name(job_identity: &str) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;

    let name = format!("Local\\CodeDwellerWorker-{job_identity}");
    std::ffi::OsStr::new(&name)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect()
}

#[cfg(windows)]
fn configure_kill_on_job_close(
    handle: windows_sys::Win32::Foundation::HANDLE,
) -> bool {
    use std::mem::{size_of, zeroed};
    use windows_sys::Win32::System::JobObjects::{
        JobObjectExtendedLimitInformation, SetInformationJobObject,
        JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    };

    let mut information: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
    information.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    unsafe {
        SetInformationJobObject(
            handle,
            JobObjectExtendedLimitInformation,
            &information as *const _ as *const _,
            size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
        ) != 0
    }
}

#[cfg(windows)]
fn resume_suspended_process(process_id: u32) -> io::Result<()> {
    use std::mem::size_of;
    use windows_sys::Win32::Foundation::{CloseHandle, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Thread32First, Thread32Next, THREADENTRY32,
        TH32CS_SNAPTHREAD,
    };
    use windows_sys::Win32::System::Threading::{
        OpenThread, ResumeThread, THREAD_SUSPEND_RESUME,
    };

    let snapshot = unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPTHREAD, 0) };
    if snapshot == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    let mut entry = THREADENTRY32 {
        dwSize: size_of::<THREADENTRY32>() as u32,
        ..Default::default()
    };
    let mut found = false;
    let mut resume_error = None;
    let mut enumerated = unsafe { Thread32First(snapshot, &mut entry) } != 0;
    while enumerated {
        if entry.th32OwnerProcessID == process_id {
            let thread = unsafe { OpenThread(THREAD_SUSPEND_RESUME, 0, entry.th32ThreadID) };
            if thread.is_null() {
                resume_error = Some(io::Error::last_os_error());
            } else {
                let resumed = unsafe { ResumeThread(thread) };
                unsafe { CloseHandle(thread) };
                if resumed != u32::MAX {
                    found = true;
                    break;
                }
                resume_error = Some(io::Error::last_os_error());
            }
        }
        enumerated = unsafe { Thread32Next(snapshot, &mut entry) } != 0;
    }
    unsafe { CloseHandle(snapshot) };
    if found {
        Ok(())
    } else {
        Err(resume_error.unwrap_or_else(|| {
            io::Error::other(format!(
                "primary thread for suspended process {process_id} was not found"
            ))
        }))
    }
}

#[cfg(windows)]
unsafe impl Send for ProcessTreeGuard {}

impl Drop for ProcessTreeGuard {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            use windows_sys::Win32::Foundation::CloseHandle;
            use windows_sys::Win32::System::JobObjects::TerminateJobObject;
            if self.armed {
                unsafe {
                    let _ = TerminateJobObject(self.handle, 1);
                }
            }
            unsafe { CloseHandle(self.handle) };
        }
        #[cfg(unix)]
        {
            if self.armed {
                unsafe extern "C" {
                    #[link_name = "kill"]
                    fn kill_process_group(process_group: i32, signal: i32) -> i32;
                }
                const SIGKILL_SIGNAL: i32 = 9;
                unsafe {
                    let _ = kill_process_group(-self.process_group_id, SIGKILL_SIGNAL);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[tokio::test]
    async fn c16_tokio_launch_assigns_job_before_immediate_descendant_runs() {
        let temp = tempfile::tempdir().unwrap();
        let started = temp.path().join("tokio-immediate-started.txt");
        let escaped = temp.path().join("tokio-immediate-escaped.txt");
        let child_script = temp.path().join("tokio-immediate-child.ps1");
        let parent_script = temp.path().join("tokio-immediate-parent.ps1");
        let quote = |path: &std::path::Path| path.to_string_lossy().replace('\'', "''");
        std::fs::write(
            &child_script,
            format!(
                "Set-Content -LiteralPath '{}' -Value started\nStart-Sleep -Milliseconds 1500\nSet-Content -LiteralPath '{}' -Value escaped\nStart-Sleep -Seconds 30\n",
                quote(&started),
                quote(&escaped),
            ),
        )
        .unwrap();
        std::fs::write(
            &parent_script,
            format!(
                "$null = Start-Process -FilePath 'powershell.exe' -ArgumentList @('-NoProfile','-ExecutionPolicy','Bypass','-File','{}') -PassThru -WindowStyle Hidden\nwhile (-not (Test-Path -LiteralPath '{}')) {{ Start-Sleep -Milliseconds 5 }}\nStart-Sleep -Seconds 30\n",
                quote(&child_script),
                quote(&started),
            ),
        )
        .unwrap();

        let mut command = tokio::process::Command::new("powershell.exe");
        command
            .args([
                "-NoProfile",
                "-ExecutionPolicy",
                "Bypass",
                "-File",
            ])
            .arg(&parent_script)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        ProcessTreeGuard::configure_tokio_command(
            &mut command,
            crate::windows_spawn::no_window_creation_flags(),
        );
        let mut child = command.spawn().unwrap();
        let mut guard = ProcessTreeGuard::assign_tokio(&child).unwrap();

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while !started.exists() && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(started.exists(), "the immediate descendant must have run");

        guard.terminate_with_code(124).unwrap();
        child.wait().await.unwrap();
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
        assert!(
            !escaped.exists(),
            "an immediately spawned Tokio descendant escaped the Job Object"
        );
    }
}
