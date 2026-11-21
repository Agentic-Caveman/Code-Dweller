//! C46: the registry of processes Flint itself started.
//!
//! `ps` lists exactly this registry and `kill` signals exactly this registry —
//! a pid outside it is refused with the executed reference's scoped refusal
//! and the foreign process is left untouched (CD observed the foreign process
//! SURVIVING a refused kill, verified with real processes).
//!
//! The platform runner registers each child at the spawn choke point through
//! [`Registration`], whose `Drop` removes the entry on every completion path,
//! so a finished child is never signalable and a recycled pid is never
//! mistaken for a live one.
use std::collections::BTreeMap;
use std::sync::{Mutex, OnceLock};
use std::time::Instant;

#[derive(Debug)]
pub struct ChildEntry {
    pub command: String,
    pub started: Instant,
}

fn children() -> &'static Mutex<BTreeMap<u32, ChildEntry>> {
    static CHILDREN: OnceLock<Mutex<BTreeMap<u32, ChildEntry>>> = OnceLock::new();
    CHILDREN.get_or_init(|| Mutex::new(BTreeMap::new()))
}

/// Record a Flint-started child.
pub fn register(pid: u32, command: String) {
    if let Ok(mut children) = children().lock() {
        children.insert(pid, ChildEntry { command, started: Instant::now() });
    }
}

/// Remove a child's entry (completion, cancellation, or termination).
pub fn unregister(pid: u32) {
    if let Ok(mut children) = children().lock() {
        children.remove(&pid);
    }
}

/// `(pid, command, elapsed_seconds)` in pid order — `ps`'s rows.
pub fn snapshot() -> Vec<(u32, String, u64)> {
    let now = Instant::now();
    match children().lock() {
        Ok(children) => children
            .iter()
            .map(|(pid, entry)| (*pid, entry.command.clone(), (now - entry.started).as_secs()))
            .collect(),
        Err(_) => Vec::new(),
    }
}

/// Registers on creation and unregisters on drop.
pub struct Registration(u32);

impl Registration {
    pub fn new(pid: u32, command: String) -> Self {
        register(pid, command);
        Self(pid)
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        unregister(self.0);
    }
}

/// C46: kill's single barrier. A pid outside Flint's own registry is never
/// signaled — `false` means "not a running Flint child" and the caller
/// reports the scoped refusal. A registered child is terminated through the
/// operating system and removed from the registry.
pub fn terminate_registered(pid: u32) -> bool {
    let registered = match children().lock() {
        Ok(children) => children.contains_key(&pid),
        Err(_) => false,
    };
    if !registered {
        return false;
    }
    let terminated = terminate_os(pid);
    if terminated {
        unregister(pid);
    }
    terminated
}

/// Whether `pid` names a process Flint itself started right now.
pub fn is_registered(pid: u32) -> bool {
    children().lock().map(|c| c.contains_key(&pid)).unwrap_or(false)
}

#[cfg(windows)]
fn terminate_os(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
    use windows_sys::Win32::System::Threading::{
        OpenProcess, TerminateProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    };
    // Ownership invariant: OpenProcess returns a handle this frame closes below or null; TerminateProcess fires on it exactly once.
    unsafe {
        let handle = OpenProcess(PROCESS_TERMINATE | PROCESS_SYNCHRONIZE, 0, pid);
        if handle.is_null() {
            return false;
        }
        // TerminateProcess is asynchronous; success must describe an exited child.
        let ok = TerminateProcess(handle, 1) != 0
            && WaitForSingleObject(handle, 5_000) == WAIT_OBJECT_0;
        CloseHandle(handle);
        ok
    }
}

#[cfg(not(windows))]
fn terminate_os(pid: u32) -> bool {
    let Ok(pid) = i32::try_from(pid) else {
        return false;
    };
    // SIGKILL cannot be caught or ignored, so successful delivery is
    // termination. This deliberately does not waitpid: reaping here would steal
    // the exit status from the supervisor that owns the child.
    // Ownership invariant: kill(2) borrows no handle and retains nothing.
    unsafe { libc::kill(pid, libc::SIGKILL) == 0 }
}
