//! Durable command-wide write evidence; this module does not own processes.

use crate::paths::CodeDwellerPaths;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, Weak};

static STORE: Mutex<()> = Mutex::new(());
type ActivityKey = (PathBuf, String);
static ACTIVITY: OnceLock<Mutex<BTreeMap<ActivityKey, Weak<()>>>> = OnceLock::new();

pub(crate) fn observe_command_activity(paths: &CodeDwellerPaths, command: &str, activity: &Arc<()>) -> Result<(), String> {
    ACTIVITY.get_or_init(Default::default).lock().map_err(|_| "command activity evidence lock poisoned")?
        .insert((paths.data_root.clone(), command.into()), Arc::downgrade(activity));
    Ok(())
}

pub(crate) fn forget_command_activity(paths: &CodeDwellerPaths, command: &str) {
    if let Some(Ok(mut activity)) = ACTIVITY.get().map(|activity| activity.lock()) {
        activity.remove(&(paths.data_root.clone(), command.into()));
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Snapshot {
    pub fingerprint: String,
    pub active: bool,
}

#[derive(Clone)]
pub(crate) enum Scope {
    Unbounded,
    // Bounded write tracking is post-v1; exercise its ledger behavior in tests
    // without exposing an unused production entry point.
    #[cfg(test)]
    Roots(Vec<std::path::PathBuf>),
}

#[derive(Clone, Serialize, Deserialize)]
enum StoredScope {
    Unbounded,
    Roots(BTreeSet<String>),
}

#[derive(Serialize, Deserialize)]
struct Ledger {
    version: u32,
    global_generation: u64,
    root_generations: BTreeMap<String, u64>,
    active: BTreeMap<String, StoredScope>,
    #[serde(default)]
    owners: BTreeMap<String, BTreeSet<String>>,
    #[serde(default)]
    hosts: BTreeMap<String, HostIdentity>,
}

#[derive(Serialize, Deserialize, PartialEq, Eq)]
struct HostIdentity {
    pid: u32,
    creation_time_100ns: Option<u64>,
}

#[cfg(windows)]
fn process_times(handle: windows_sys::Win32::Foundation::HANDLE) -> Result<(u64, u64), String> {
    use windows_sys::Win32::Foundation::FILETIME;
    let mut creation: FILETIME = unsafe { std::mem::zeroed() };
    let mut exit: FILETIME = unsafe { std::mem::zeroed() };
    let mut kernel: FILETIME = unsafe { std::mem::zeroed() };
    let mut user: FILETIME = unsafe { std::mem::zeroed() };
    if unsafe { windows_sys::Win32::System::Threading::GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user) } == 0 {
        return Err(format!("inspect background host identity: {}", std::io::Error::last_os_error()));
    }
    let value = |time: FILETIME| ((time.dwHighDateTime as u64) << 32) | time.dwLowDateTime as u64;
    Ok((value(creation), value(exit)))
}

fn current_host() -> Result<HostIdentity, String> {
    #[cfg(windows)]
    let creation_time_100ns = Some(process_times(unsafe { windows_sys::Win32::System::Threading::GetCurrentProcess() })?.0);
    #[cfg(not(windows))]
    let creation_time_100ns = None;
    Ok(HostIdentity { pid: std::process::id(), creation_time_100ns })
}

fn host_exited(host: &HostIdentity) -> Result<bool, String> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_INVALID_PARAMETER};
        use windows_sys::Win32::System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION};
        let creation = host.creation_time_100ns.filter(|value| *value != 0)
            .ok_or("background host creation identity is unknown")?;
        if host.pid == 0 { return Err("background host PID is invalid".into()); }
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, host.pid) };
        if handle.is_null() {
            return if unsafe { GetLastError() } == ERROR_INVALID_PARAMETER { Ok(true) }
                else { Err(format!("inspect background host liveness: {}", std::io::Error::last_os_error())) };
        }
        let times = process_times(handle);
        unsafe { CloseHandle(handle); }
        let (observed_creation, exit) = times?;
        Ok(observed_creation != creation || exit != 0)
    }
    #[cfg(not(windows))]
    {
        let _ = host;
        Ok(false)
    }
}

fn normalized_root(root: &Path) -> Result<String, String> {
    let root = std::fs::canonicalize(root)
        .map_err(|error| format!("resolve background write root: {error}"))?;
    let root = crate::paths::strip_windows_verbatim_prefix(root);
    let value = root.to_str().ok_or("background write root is not UTF-8")?.to_string();
    #[cfg(windows)]
    let value = value.to_lowercase();
    Ok(value)
}

fn stored_scope(scope: Scope) -> Result<StoredScope, String> {
    match scope {
        Scope::Unbounded => Ok(StoredScope::Unbounded),
        #[cfg(test)]
        Scope::Roots(roots) => {
            if roots.is_empty() {
                return Err("bounded background write scope requires roots".into());
            }
            Ok(StoredScope::Roots(roots.iter().map(|root| normalized_root(root)).collect::<Result<_, _>>()?))
        }
    }
}

fn ledger_path(paths: &CodeDwellerPaths) -> PathBuf {
    super::execution_owners_root(paths).join("write-windows").join("ledger.json")
}

fn read(paths: &CodeDwellerPaths) -> Result<Ledger, String> {
    match std::fs::read(ledger_path(paths)) {
        Ok(bytes) => {
            let ledger: Ledger = serde_json::from_slice(&bytes)
                .map_err(|error| format!("parse background write evidence: {error}"))?;
            if ledger.version != 1 || ledger.active.iter().any(|(key, scope)| {
                key.trim().is_empty() || matches!(scope, StoredScope::Roots(roots) if roots.is_empty())
            }) {
                return Err("invalid background write evidence".into());
            }
            Ok(ledger)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Ledger {
            version: 1, global_generation: 0, root_generations: BTreeMap::new(), active: BTreeMap::new(), owners: BTreeMap::new(), hosts: BTreeMap::new(),
        }),
        Err(error) => Err(format!("read background write evidence: {error}")),
    }
}

fn bump(ledger: &mut Ledger, scope: &StoredScope) -> Result<(), String> {
    fn advance(value: &mut u64) -> Result<(), String> {
        *value = value.checked_add(1).ok_or("background write generation exhausted")?;
        Ok(())
    }
    match scope {
        StoredScope::Unbounded => advance(&mut ledger.global_generation),
        StoredScope::Roots(roots) => {
            for root in roots {
                advance(ledger.root_generations.entry(root.clone()).or_default())?;
            }
            Ok(())
        }
    }
}

fn update(paths: &CodeDwellerPaths, change: impl FnOnce(&mut Ledger) -> Result<(), String>) -> Result<(), String> {
    let _guard = STORE.lock().map_err(|_| "background write evidence lock poisoned")?;
    let mut ledger = read(paths)?;
    change(&mut ledger)?;
    let bytes = serde_json::to_vec(&ledger).map_err(|error| error.to_string())?;
    super::replace_execution_owner(&ledger_path(paths), &bytes)
}

/// Call before allowing any command writer to outlive its exclusive lease.
pub(crate) fn begin(paths: &CodeDwellerPaths, command: &str, scope: Scope) -> Result<(), String> {
    if command.trim().is_empty() || command.len() > 256 {
        return Err("background write evidence requires a valid command handle".into());
    }
    let scope = stored_scope(scope)?;
    let host = current_host()?;
    update(paths, |ledger| {
        if ledger.active.contains_key(command) {
            return Err("background command write window already exists".into());
        }
        bump(ledger, &scope)?;
        ledger.active.insert(command.to_string(), scope);
        ledger.hosts.insert(command.to_string(), host);
        Ok(())
    })
}

/// Expand before granting additional write authority; revocation never shrinks a live window.
#[cfg(test)]
pub(crate) fn expand(paths: &CodeDwellerPaths, command: &str, scope: Scope) -> Result<(), String> {
    let scope = stored_scope(scope)?;
    update(paths, |ledger| {
        let prior = ledger.active.get(command).ok_or("background write window not found")?;
        let merged = match (prior, scope) {
            (StoredScope::Roots(left), StoredScope::Roots(right)) => {
                StoredScope::Roots(left.union(&right).cloned().collect())
            }
            _ => StoredScope::Unbounded,
        };
        bump(ledger, &merged)?;
        ledger.active.insert(command.to_string(), merged);
        Ok(())
    })
}

/// The caller must prove the entire command and all owned trees have settled.
/// A UI terminal/lost status or one exited native child is insufficient.
pub(crate) fn finish(paths: &CodeDwellerPaths, command: &str) -> Result<(), String> {
    update(paths, |ledger| {
        for owner in ledger.owners.get(command).into_iter().flatten() {
            if !matches!(super::load_execution_owner(paths, owner)?.state, super::ExecutionOwnershipState::Finalized { .. }) {
                return Err("background command still has unresolved native execution ownership".into());
            }
        }
        let scope = ledger.active.remove(command).ok_or("background write window not found")?;
        ledger.owners.remove(command);
        ledger.hosts.remove(command);
        bump(ledger, &scope)
    })
}

pub(super) fn attach_owner(paths: &CodeDwellerPaths, command: &str, owner: &str) -> Result<(), String> {
    let record = super::load_execution_owner(paths, owner)?;
    if !matches!(record.state, super::ExecutionOwnershipState::BackgroundOwned { ref lease, .. }
        if lease.background_handle == command) {
        return Err("background write owner has no matching durable command custody".into());
    }
    update(paths, |ledger| {
        if !ledger.active.contains_key(command) {
            return Err("background write window not found".into());
        }
        ledger.owners.entry(command.to_string()).or_default().insert(owner.to_string());
        Ok(())
    })
}

fn overlaps(left: &str, right: &str) -> bool {
    Path::new(left).starts_with(right) || Path::new(right).starts_with(left)
}

pub(crate) fn command_active(paths: &CodeDwellerPaths, command: &str) -> Result<bool, String> {
    let _guard = STORE.lock().map_err(|_| "background write evidence lock poisoned")?;
    Ok(read(paths)?.active.contains_key(command))
}

pub(crate) fn snapshot(paths: &CodeDwellerPaths, root: &Path) -> Result<Snapshot, String> {
    let root = normalized_root(root)?;
    let _guard = STORE.lock().map_err(|_| "background write evidence lock poisoned")?;
    let ledger = read(paths)?;
    let generations: BTreeMap<_, _> = ledger.root_generations.iter()
        .filter(|(writer, _)| overlaps(writer, &root)).collect();
    let active = ledger.active.values().any(|scope| match scope {
        StoredScope::Unbounded => true,
        StoredScope::Roots(roots) => roots.iter().any(|writer| overlaps(writer, &root)),
    });
    let encoded = serde_json::to_vec(&(ledger.global_generation, generations)).map_err(|error| error.to_string())?;
    Ok(Snapshot { fingerprint: format!("{:x}", Sha256::digest(encoded)), active })
}

pub(super) fn recover_settled_after_restart(paths: &CodeDwellerPaths) -> Result<usize, String> {
    recover_settled_commands(paths).map(|commands| commands.len())
}

pub(crate) fn recover_settled_commands(paths: &CodeDwellerPaths) -> Result<Vec<String>, String> {
    recover_settled_commands_with(paths, |_| Ok(()))
}

pub(crate) fn recover_settled_commands_with(paths: &CodeDwellerPaths, mut persist_status: impl FnMut(&str) -> Result<(), String>) -> Result<Vec<String>, String> {
    let mut commands = Vec::new();
    update(paths, |ledger| {
        if ledger.active.is_empty() { return Ok(()); }
        // A host can die between native creation and command association.
        // Until that seam is journaled, require every native owner to settle.
        for owner in super::execution_owner_ids(paths)? {
            if !matches!(super::load_execution_owner(paths, &owner)?.state, super::ExecutionOwnershipState::Finalized { .. }) {
                return Ok(());
            }
        }
        let settled: Vec<_> = ledger.active.keys().filter(|command| {
            ledger.hosts.get(*command).is_some_and(|host| {
                host_exited(host).unwrap_or(false) || current_host().is_ok_and(|current| current == *host)
                    && ACTIVITY.get().and_then(|activity| activity.lock().ok())
                        .and_then(|activity| activity.get(&(paths.data_root.clone(), (*command).clone())).map(|proof| proof.upgrade().is_none())) == Some(true)
            })
                && ledger.owners.get(*command).into_iter().flatten().all(|owner| {
                    super::load_execution_owner(paths, owner).is_ok_and(|record|
                        matches!(record.state, super::ExecutionOwnershipState::Finalized { .. }))
                })
        }).cloned().collect();
        for command in settled {
            persist_status(&command)?;
            let scope = ledger.active.remove(&command).expect("selected active command");
            ledger.owners.remove(&command);
            ledger.hosts.remove(&command);
            bump(ledger, &scope)?;
            commands.push(command);
        }
        Ok(())
    })?;
    for command in &commands { forget_command_activity(paths, command); }
    Ok(commands)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_host_lost_window_recovers_only_after_all_command_activity_drops() {
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(temp.path().join("data"));
        let activity = Arc::new(());
        observe_command_activity(&paths, "lost", &activity).unwrap();
        begin(&paths, "lost", Scope::Unbounded).unwrap();
        assert_eq!(recover_settled_after_restart(&paths).unwrap(), 0);
        drop(activity);
        assert_eq!(recover_settled_after_restart(&paths).unwrap(), 1);
        assert!(!command_active(&paths, "lost").unwrap());
    }

    #[cfg(windows)]
    #[test]
    fn abandoned_window_requires_actual_host_exit() {
        const CHILD_ROOT: &str = "CDW_BACKGROUND_WINDOW_CHILD_ROOT";
        if let Some(root) = std::env::var_os(CHILD_ROOT) {
            let paths = CodeDwellerPaths::for_data_root(PathBuf::from(root).join("data"));
            begin(&paths, "dead-host", Scope::Unbounded).unwrap();
            return;
        }
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(temp.path().join("data"));
        begin(&paths, "live-host", Scope::Unbounded).unwrap();
        assert_eq!(recover_settled_after_restart(&paths).unwrap(), 0);
        assert!(command_active(&paths, "live-host").unwrap());
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        crate::windows_spawn::mark_no_window(&mut child);
        let output = child.args(["--exact", "worker_execution::background_writes::tests::abandoned_window_requires_actual_host_exit", "--nocapture"])
            .env(CHILD_ROOT, temp.path()).output().unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        assert!(command_active(&paths, "dead-host").unwrap());
        assert_eq!(recover_settled_after_restart(&paths).unwrap(), 1);
        assert!(!command_active(&paths, "dead-host").unwrap());
        assert!(command_active(&paths, "live-host").unwrap());
    }

    #[cfg(windows)]
    #[test]
    fn restart_keeps_unknown_native_ownership_and_missing_host_identity() {
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(temp.path().join("data"));
        begin(&paths, "unknown-native", Scope::Unbounded).unwrap();
        begin(&paths, "unknown-host", Scope::Unbounded).unwrap();
        update(&paths, |ledger| {
            ledger.hosts.get_mut("unknown-native").unwrap().creation_time_100ns =
                Some(current_host()?.creation_time_100ns.unwrap() + 1);
            ledger.owners.insert("unknown-native".into(), BTreeSet::from(["missing-owner".into()]));
            ledger.hosts.remove("unknown-host");
            Ok(())
        }).unwrap();
        assert!(finish(&paths, "unknown-native").is_err());
        assert_eq!(recover_settled_after_restart(&paths).unwrap(), 0);
        assert!(command_active(&paths, "unknown-native").unwrap());
        assert!(command_active(&paths, "unknown-host").unwrap());
    }

    #[test]
    fn overlapping_windows_and_complete_intervals_change_evidence() {
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(temp.path().join("data"));
        let root = temp.path().join("workspace");
        std::fs::create_dir_all(root.join("nested")).unwrap();
        let before = snapshot(&paths, &root).unwrap();
        begin(&paths, "command", Scope::Roots(vec![root.join("nested")])).unwrap();
        assert!(snapshot(&paths, &root).unwrap().active);
        assert!(snapshot(&paths, &root.join("nested")).unwrap().active);
        finish(&paths, "command").unwrap();
        let after = snapshot(&paths, &root).unwrap();
        assert!(!after.active);
        assert_ne!(before.fingerprint, after.fingerprint);
        assert_eq!(after, snapshot(&paths, &root).unwrap());
    }

    #[test]
    fn disjoint_roots_stay_independent_but_host_writes_are_global() {
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(temp.path().join("data"));
        let left = temp.path().join("left");
        let right = temp.path().join("right");
        std::fs::create_dir_all(&left).unwrap();
        std::fs::create_dir_all(&right).unwrap();
        let before = snapshot(&paths, &right).unwrap();
        begin(&paths, "bounded", Scope::Roots(vec![left])).unwrap();
        assert_eq!(before, snapshot(&paths, &right).unwrap());
        begin(&paths, "host", Scope::Unbounded).unwrap();
        assert!(snapshot(&paths, &right).unwrap().active);
        finish(&paths, "host").unwrap();
        assert!(!snapshot(&paths, &right).unwrap().active);
        assert_ne!(before.fingerprint, snapshot(&paths, &right).unwrap().fingerprint);
    }

    #[test]
    fn expansion_and_multiple_writers_cannot_clear_each_other() {
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(temp.path().join("data"));
        let root = temp.path().join("workspace");
        std::fs::create_dir_all(&root).unwrap();
        begin(&paths, "one", Scope::Roots(vec![root.clone()])).unwrap();
        begin(&paths, "two", Scope::Roots(vec![root.clone()])).unwrap();
        finish(&paths, "one").unwrap();
        assert!(snapshot(&paths, &root).unwrap().active);
        expand(&paths, "two", Scope::Unbounded).unwrap();
        expand(&paths, "two", Scope::Roots(vec![root.clone()])).unwrap();
        assert!(snapshot(&paths, temp.path()).unwrap().active);
        finish(&paths, "two").unwrap();
        assert!(!snapshot(&paths, &root).unwrap().active);
        assert!(finish(&paths, "two").is_err());
    }

    #[test]
    fn corrupt_ledger_and_missing_roots_fail_closed() {
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(temp.path().join("data"));
        assert!(begin(&paths, "missing", Scope::Roots(vec![temp.path().join("absent")])).is_err());
        let directory = super::super::execution_owners_root(&paths).join("write-windows");
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(directory.join("ledger.json"), b"interrupted").unwrap();
        assert!(snapshot(&paths, temp.path()).is_err());
        assert!(begin(&paths, "host", Scope::Unbounded).is_err());
    }
}
