//! Release exclusivity only after resume and durable background custody.

use crate::paths::CodeDwellerPaths;
use crate::worker_workspace::WorkspaceMutationLease;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, OnceLock, Weak};

type Key = (PathBuf, String);
static HANDOFFS: OnceLock<Mutex<HashMap<Key, Weak<Mutex<State>>>>> = OnceLock::new();

fn handoffs() -> &'static Mutex<HashMap<Key, Weak<Mutex<State>>>> {
    HANDOFFS.get_or_init(Default::default)
}

struct State {
    handle: Option<String>,
    lease: Option<WorkspaceMutationLease>,
    resumed: bool,
    transferred: bool,
    settling: bool,
}

impl State {
    fn release_if_ready(&mut self) {
        if self.resumed && self.transferred && !self.settling {
            self.lease.take();
        }
    }
}

pub(crate) struct HeldLease {
    key: Key,
    domain: String,
    state: Arc<Mutex<State>>,
}

pub(crate) struct RestoreLease<'a>(&'a HeldLease);

impl Drop for RestoreLease<'_> {
    fn drop(&mut self) { self.0.reacquire(); }
}

impl HeldLease {
    pub(crate) fn new(paths: &CodeDwellerPaths, owner: &str, handle: Option<&str>, domain: &str, lease: WorkspaceMutationLease) -> Self {
        let key = (paths.data_root.clone(), owner.to_string());
        let state = Arc::new(Mutex::new(State {
            handle: handle.map(str::to_string), lease: Some(lease), resumed: false, transferred: false, settling: false,
        }));
        handoffs().lock().unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(key.clone(), Arc::downgrade(&state));
        Self { key, domain: domain.to_string(), state }
    }

    #[cfg(test)]
    pub(crate) fn resumed(&self) {
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        state.resumed = true;
        state.release_if_ready();
    }

    pub(crate) fn resume_sink(&self) -> Arc<dyn Fn() + Send + Sync> {
        let state = self.state.clone();
        Arc::new(move || {
            let mut state = state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            state.resumed = true;
            state.release_if_ready();
        })
    }

    pub(crate) fn restore_after_scope(&self) -> RestoreLease<'_> { RestoreLease(self) }

    pub(crate) fn reacquire(&self) {
        let needs_lease = {
            let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            state.settling = true;
            state.lease.is_none()
        };
        if needs_lease {
            let lease = crate::worker_workspace::acquire_workspace_mutation_lease_for_domain(&self.domain);
            self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner).lease = Some(lease);
        }
    }
}

impl Drop for HeldLease {
    fn drop(&mut self) {
        handoffs().lock().unwrap_or_else(std::sync::PoisonError::into_inner).remove(&self.key);
    }
}

pub(super) fn transferred(paths: &CodeDwellerPaths, owner: &str, handle: &str) -> Result<(), String> {
    let state = handoffs().lock().unwrap_or_else(std::sync::PoisonError::into_inner)
        .get(&(paths.data_root.clone(), owner.to_string())).and_then(Weak::upgrade);
    let Some(state) = state else { return Ok(()); };
    if !super::background_writes::command_active(paths, handle)? {
        return Ok(());
    }
    let mut state = state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if state.handle.as_deref() == Some(handle) {
        state.transferred = true;
        state.release_if_ready();
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn both_event_orders_release_only_after_resume_and_durable_transfer() {
        for transfer_first in [true, false] {
            let temp = tempfile::tempdir().unwrap();
            let paths = CodeDwellerPaths::for_data_root(temp.path().join("data"));
            super::super::background_writes::begin(&paths, "command", super::super::background_writes::Scope::Unbounded).unwrap();
            let domain = format!("handoff-{}", uuid::Uuid::new_v4());
            let lease = crate::worker_workspace::acquire_workspace_mutation_lease_for_domain(&domain);
            let held = HeldLease::new(&paths, "owner", Some("command"), &domain, lease);
            let (acquired_tx, acquired_rx) = mpsc::channel();
            let waiting_domain = domain.clone();
            let waiter = std::thread::spawn(move || {
                let _lease = crate::worker_workspace::acquire_workspace_mutation_lease_for_domain(&waiting_domain);
                let _ = acquired_tx.send(());
            });
            if transfer_first { transferred(&paths, "owner", "command").unwrap(); } else { held.resumed(); }
            assert!(acquired_rx.recv_timeout(Duration::from_millis(50)).is_err());
            if transfer_first { held.resumed(); } else { transferred(&paths, "owner", "command").unwrap(); }
            let acquired = acquired_rx.recv_timeout(Duration::from_secs(2)).is_ok();
            drop(held);
            waiter.join().unwrap();
            assert!(acquired, "edits remain blocked after both handoff facts");
        }
    }

    #[test]
    fn missing_window_and_wrong_handle_keep_exclusivity() {
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(temp.path().join("data"));
        let domain = format!("handoff-{}", uuid::Uuid::new_v4());
        let lease = crate::worker_workspace::acquire_workspace_mutation_lease_for_domain(&domain);
        let held = HeldLease::new(&paths, "owner", Some("command"), &domain, lease);
        held.resumed();
        transferred(&paths, "owner", "command").unwrap();
        super::super::background_writes::begin(&paths, "other", super::super::background_writes::Scope::Unbounded).unwrap();
        transferred(&paths, "owner", "other").unwrap();
        let (tx, rx) = mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let _lease = crate::worker_workspace::acquire_workspace_mutation_lease_for_domain(&domain);
            let _ = tx.send(());
        });
        assert!(rx.recv_timeout(Duration::from_millis(50)).is_err());
        drop(held);
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        waiter.join().unwrap();
    }

    #[test]
    fn unwinding_restores_exclusivity_before_source_epoch_cleanup() {
        let temp = tempfile::tempdir().unwrap();
        let paths = CodeDwellerPaths::for_data_root(temp.path().join("data"));
        super::super::background_writes::begin(&paths, "command", super::super::background_writes::Scope::Unbounded).unwrap();
        let domain = format!("handoff-{}", uuid::Uuid::new_v4());
        let lease = crate::worker_workspace::acquire_workspace_mutation_lease_for_domain(&domain);
        let held = HeldLease::new(&paths, "owner", Some("command"), &domain, lease);
        held.resumed();
        transferred(&paths, "owner", "command").unwrap();
        assert!(std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _restore = held.restore_after_scope();
            panic!("exercise native launch unwinding");
        })).is_err());
        let (tx, rx) = mpsc::channel();
        let waiter = std::thread::spawn(move || {
            let _lease = crate::worker_workspace::acquire_workspace_mutation_lease_for_domain(&domain);
            let _ = tx.send(());
        });
        assert!(rx.recv_timeout(Duration::from_millis(50)).is_err());
        drop(held);
        rx.recv_timeout(Duration::from_secs(2)).unwrap();
        waiter.join().unwrap();
    }
}
