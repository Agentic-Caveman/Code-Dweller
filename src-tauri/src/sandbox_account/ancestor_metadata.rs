//! Non-inheriting directory attributes only; never directory listing or file-content access.
use crate::paths::CodeDwellerPaths;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Mutex;

static LOCK: Mutex<()> = Mutex::new(());
#[derive(Serialize, Deserialize)]
struct Holder { data_root: PathBuf, owner: String }
#[derive(Serialize, Deserialize)]
struct Record {
    identity: String,
    sid: String,
    generation: u64,
    holders: BTreeMap<String, Holder>,
}
#[derive(Default, Serialize, Deserialize)]
struct Ledger { records: BTreeMap<String, Record> }

fn read(root: &Path) -> Result<Ledger, String> {
    match std::fs::read(root.join("sandbox-ancestor-metadata.json")) {
        Ok(bytes) => serde_json::from_slice(&bytes).map_err(|error| format!("ancestor metadata ledger is unreadable: {error}")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Ledger::default()),
        Err(error) => Err(error.to_string()),
    }
}
fn save(root: &Path, ledger: &Ledger) -> Result<(), String> {
    std::fs::create_dir_all(root).map_err(|error| error.to_string())?;
    let temp = root.join(format!(".ancestor-metadata-{}.tmp", uuid::Uuid::new_v4()));
    let mut file = std::fs::File::create_new(&temp).map_err(|error| error.to_string())?;
    use std::io::Write;
    file.write_all(&serde_json::to_vec(ledger).map_err(|error| error.to_string())?).map_err(|error| error.to_string())?;
    file.sync_all().map_err(|error| error.to_string())?;
    drop(file);
    crate::tool_loop::replace_staged(&temp, &root.join("sandbox-ancestor-metadata.json")).map_err(|error| format!("commit ancestor metadata ledger: {error}"))
}
fn file_lock(root: &Path) -> Result<std::fs::File, String> {
    std::fs::create_dir_all(root).map_err(|error| error.to_string())?;
    let file = std::fs::OpenOptions::new().read(true).write(true).create(true).truncate(false)
        .open(root.join("sandbox-ancestor-metadata.lock")).map_err(|error| error.to_string())?;
    file.lock().map_err(|error| error.to_string())?;
    Ok(file)
}
fn same_identity(path: &str, record: &Record) -> Result<(), String> {
    if super::directory_identity_for_ordinary_access(path)? != record.identity {
        return Err(format!("ancestor metadata directory identity changed: {path}"));
    }
    Ok(())
}
fn reap_settled(root: &Path, ledger: &mut Ledger) -> Result<(), String> {
    for record in ledger.records.values_mut() {
        record.holders.retain(|_, holder| {
            let paths = CodeDwellerPaths::for_data_root(holder.data_root.clone());
            !crate::worker_execution::load_execution_owner(&paths, &holder.owner).is_ok_and(|owner|
                matches!(owner.state, crate::worker_execution::ExecutionOwnershipState::Finalized { .. }))
        });
    }
    clean_empty(root, ledger)
}
fn clean_empty(root: &Path, ledger: &mut Ledger) -> Result<(), String> {
    let empty: Vec<_> = ledger.records.iter().filter(|(_, record)| record.holders.is_empty()).map(|(path, _)| path.clone()).collect();
    for path in empty {
        let record = &ledger.records[&path];
        same_identity(&path, record)?;
        crate::agent_subprocess::windows::change_sandbox_ancestor_metadata_ace(&record.sid, &path, false, true)?;
        ledger.records.remove(&path);
        save(root, ledger)?;
    }
    Ok(())
}

pub(crate) struct Guard { root: PathBuf, holder: String, closed: bool }
impl Guard {
    pub(crate) fn acquire(paths: &CodeDwellerPaths, owner: &str, launch: &crate::agent_subprocess::DedicatedUserLaunch, roots: &[PathBuf]) -> Result<Self, String> {
        let account = super::load_sandbox_record(&paths.data_root).map_err(|error| error.to_string())?.ok_or("ancestor metadata account is missing")?;
        let root = super::sandbox_shared_toolchain_ledger_root(&paths.data_root, &account);
        let holder = format!("{}:{owner}", paths.data_root.display());
        let mut guard = Self { root, holder, closed: false };
        let result: Result<(), String> = (|| {
            let _mutex = LOCK.lock().map_err(|_| "ancestor metadata lock poisoned")?;
            let _file = file_lock(&guard.root)?;
            let mut ledger = read(&guard.root)?;
            if let Err(error) = reap_settled(&guard.root, &mut ledger) {
                eprintln!("[containment] unrelated ancestor cleanup evidence retained: {error}");
            }
            let roots = roots.iter().map(std::fs::canonicalize).collect::<Result<Vec<_>, _>>().map_err(|error| error.to_string())?;
            let ancestors: BTreeSet<_> = roots.iter().flat_map(|root| root.ancestors().skip(1)).map(|path|
                crate::paths::strip_windows_verbatim_prefix(path.to_path_buf()).to_string_lossy().into_owned()).collect();
            let ancestors: Vec<_> = ancestors.into_iter().collect();
            let visibility = crate::agent_subprocess::windows::sandbox_metadata_visibility(launch, &ancestors)?;
            for (path, visible) in ancestors.iter().zip(visibility) {
                if let Some(record) = ledger.records.get_mut(path) {
                    same_identity(path, record)?;
                    if record.sid != account.account_sid || record.generation != account.account_generation {
                        return Err("ancestor metadata account identity changed; old evidence retained".into());
                    }
                    record.holders.insert(guard.holder.clone(), Holder { data_root: paths.data_root.clone(), owner: owner.into() });
                    save(&guard.root, &ledger)?;
                } else if !visible {
                    crate::agent_subprocess::windows::change_sandbox_ancestor_metadata_ace(&account.account_sid, path, true, false)?;
                    ledger.records.insert(path.clone(), Record {
                        identity: super::directory_identity_for_ordinary_access(path)?, sid: account.account_sid.clone(), generation: account.account_generation,
                        holders: BTreeMap::from([(guard.holder.clone(), Holder { data_root: paths.data_root.clone(), owner: owner.into() })]),
                    });
                    save(&guard.root, &ledger)?;
                    crate::agent_subprocess::windows::change_sandbox_ancestor_metadata_ace(&account.account_sid, path, true, true)?;
                    same_identity(path, &ledger.records[path])?;
                }
            }
            if crate::agent_subprocess::windows::sandbox_metadata_visibility(launch, &ancestors)?.iter().any(|visible| !visible) {
                return Err("sandbox ancestor metadata remains inaccessible; no broader grant or host fallback was attempted".into());
            }
            Ok(())
        })();
        if let Err(error) = result {
            let cleanup = guard.close();
            return Err(format!("{error}; ancestor metadata cleanup={cleanup:?}"));
        }
        Ok(guard)
    }
    pub(crate) fn close(&mut self) -> Result<(), String> {
        if self.closed { return Ok(()); }
        let _mutex = LOCK.lock().map_err(|_| "ancestor metadata lock poisoned")?;
        let _file = file_lock(&self.root)?;
        let mut ledger = read(&self.root)?;
        for record in ledger.records.values_mut() { record.holders.remove(&self.holder); }
        save(&self.root, &ledger)?;
        clean_empty(&self.root, &mut ledger)?;
        self.closed = true;
        Ok(())
    }
}
impl Drop for Guard {
    fn drop(&mut self) {
        if let Err(error) = self.close() { eprintln!("[containment] ancestor metadata cleanup retained for recovery: {error}"); }
    }
}
