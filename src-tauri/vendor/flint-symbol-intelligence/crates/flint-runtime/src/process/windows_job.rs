//! Windows Job Object guard for long-lived owned processes.

use super::process_io_error;
use flint_core::FlintError;
use std::mem::{size_of, zeroed};
use std::ptr::null;
use tokio::process::Child;
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};

pub struct Job(HANDLE);

// Ownership invariant: the wrapped HANDLE is exclusively owned by this guard;
// kernel job APIs are thread-safe, so moving the guard between threads is sound.
unsafe impl Send for Job {}

impl Job {
    /// Attach the child's process handle to a fresh kill-on-close Job Object.
    /// Every descendant the child spawns joins the job, so closing the job
    /// handle terminates the whole owned tree.
    pub fn attach(child: &Child) -> Result<Self, FlintError> {
        let process = child.raw_handle().ok_or_else(|| {
            FlintError::new(
                flint_core::ErrorCode::CapabilitySpawnFailed,
                "owned child has no process handle",
            )
            .construct("external_process")
        })?;
        // Ownership invariant: the returned HANDLE is uniquely owned by this guard until Drop closes it.
        let job = unsafe { CreateJobObjectW(null(), null()) };
        if job.is_null() {
            return Err(process_io_error(std::io::Error::last_os_error()));
        }
        // Ownership invariant: zero-initialization of the plain-data limits struct is sound and
        // the configured job HANDLE is exclusively owned by this guard.
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // Ownership invariant: this guard owns the job HANDLE being configured.
        if unsafe {
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                &limits as *const _ as _,
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        } == 0
        {
            let error = std::io::Error::last_os_error();
            // Ownership invariant: this error path owns the job HANDLE it closes here.
            unsafe {
                CloseHandle(job);
            }
            return Err(process_io_error(error));
        }
        // Ownership invariant: this guard owns the job HANDLE; the child process HANDLE is owned by the spawned child.
        if unsafe { AssignProcessToJobObject(job, process as _) } == 0 {
            let error = std::io::Error::last_os_error();
            // Ownership invariant: this error path owns the job HANDLE it closes here.
            unsafe {
                CloseHandle(job);
            }
            return Err(process_io_error(error));
        }
        Ok(Self(job))
    }

    pub(crate) fn terminate(&self) {
        // Ownership invariant: this guard owns the live Job HANDLE being terminated.
        unsafe {
            windows_sys::Win32::System::JobObjects::TerminateJobObject(self.0, 1);
        }
    }

}

impl Drop for Job {
    fn drop(&mut self) {
        // Ownership invariant: this is the unique close for the Job HANDLE retained by this guard;
        // JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE terminates every process in the owned tree here.
        unsafe {
            CloseHandle(self.0);
        }
    }
}
