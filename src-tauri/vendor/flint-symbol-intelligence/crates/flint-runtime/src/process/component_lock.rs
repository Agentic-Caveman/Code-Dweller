//! Native component-install locks beside the platform ownership code.
//!
//! This is a kernel advisory lock (flock on Unix, LockFileEx on Windows), not
//! a stale lockfile convention: the OS releases it if the owner dies.

use std::fs;
use std::path::Path;

pub struct ComponentLock {
    _file: fs::File,
}

impl Drop for ComponentLock {
    fn drop(&mut self) {
        #[cfg(unix)]
        {
            use std::os::unix::io::AsRawFd;
            // Ownership invariant: this guard owns the locked fd until unlock.
            unsafe {
                libc::flock(self._file.as_raw_fd(), libc::LOCK_UN);
            }
        }
    }
}

#[cfg(windows)]
fn lock_file_exclusive(file: &fs::File) -> std::io::Result<()> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        LockFileEx, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY,
    };
    use windows_sys::Win32::System::IO::OVERLAPPED;
    // Ownership invariant: this guard owns the handle being locked.
    let mut overlapped: OVERLAPPED = unsafe { std::mem::zeroed() };
    let ok = unsafe {
        LockFileEx(
            file.as_raw_handle(),
            LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY,
            0,
            1,
            0,
            &mut overlapped,
        )
    };
    if ok == 0 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(unix)]
fn lock_file_exclusive(file: &fs::File) -> std::io::Result<()> {
    use std::os::unix::io::AsRawFd;
    // Ownership invariant: this guard owns the fd being flocked.
    let result = unsafe { libc::flock(file.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) };
    if result == -1 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Acquire an exclusive install lock at `path`, creating the backing file
/// through the filesystem choke point.
pub fn acquire_lock(path: &Path) -> std::io::Result<ComponentLock> {
    let file = crate::filesystem::open_lock_file(path)?;
    lock_file_exclusive(&file).map_err(|error| {
        std::io::Error::new(
            error.kind(),
            format!("component install lock is held elsewhere: {}", path.display()),
        )
    })?;
    Ok(ComponentLock { _file: file })
}
