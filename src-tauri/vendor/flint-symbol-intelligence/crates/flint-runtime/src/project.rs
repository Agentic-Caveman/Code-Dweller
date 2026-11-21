//! Weak-reference project-session map keyed by canonical project identity.

use crate::mutation::MutationBroker;
use flint_core::CanonicalProjectIdentity;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, Weak};

struct RegistryInner {
    sessions: Mutex<HashMap<PathBuf, Weak<MutationBroker>>>,
}

/// Shared registry of live project sessions. Sessions live exactly as long as
/// at least one lease references them; the map itself only holds weak
/// references and never resurrects a dropped session.
pub struct ProjectRegistry {
    inner: Arc<RegistryInner>,
}

impl Default for ProjectRegistry {
    fn default() -> Self {
        Self::new()
    }
}

impl ProjectRegistry {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(RegistryInner {
                sessions: Mutex::new(HashMap::new()),
            }),
        }
    }

    /// Acquire a lease on the session for the canonical root of `root`,
    /// creating the session when no live one exists. Canonical path aliasing
    /// (different spellings of the same directory) shares one session.
    pub fn lease(&self, root: &Path) -> std::io::Result<ProjectLease> {
        let canonical = crate::filesystem::canonicalize_or_create(root)?;
        let broker = {
            let mut sessions = self.inner.sessions.lock().unwrap();
            purge_dead(&mut sessions);
            match sessions.get(&canonical).and_then(Weak::upgrade) {
                Some(broker) => broker,
                None => {
                    let broker = Arc::new(MutationBroker::new(identity_for(&canonical)));
                    sessions.insert(canonical.clone(), Arc::downgrade(&broker));
                    broker
                }
            }
        };
        Ok(ProjectLease {
            inner: Arc::clone(&self.inner),
            canonical_root: canonical,
            broker,
        })
    }

    /// Commands use the deepest explicitly open project containing their cwd.
    pub(crate) fn lease_for_execution(&self, cwd: &Path) -> std::io::Result<ProjectLease> {
        let canonical = crate::filesystem::canonicalize_or_create(cwd)?;
        let broker = {
            let mut sessions = self.inner.sessions.lock().unwrap();
            purge_dead(&mut sessions);
            sessions.iter()
                .filter(|(root, _)| canonical.starts_with(root))
                .filter_map(|(root, broker)| broker.upgrade().map(|broker| (root.components().count(), broker)))
                .max_by_key(|(depth, _)| *depth)
                .map(|(_, broker)| broker)
        };
        match broker {
            Some(broker) => Ok(ProjectLease {
                inner: Arc::clone(&self.inner),
                canonical_root: broker.identity().canonical_root.clone(),
                broker,
            }),
            None => self.lease(&canonical),
        }
    }

    /// Number of sessions with at least one live lease.
    pub fn active_sessions(&self) -> usize {
        let mut sessions = self.inner.sessions.lock().unwrap();
        purge_dead(&mut sessions);
        sessions.len()
    }

    pub fn session_identity(&self, root: &Path) -> std::io::Result<Option<CanonicalProjectIdentity>> {
        let canonical = crate::filesystem::canonicalize_or_create(root)?;
        let sessions = self.inner.sessions.lock().unwrap();
        Ok(sessions
            .get(&canonical)
            .and_then(Weak::upgrade)
            .map(|broker| broker.identity().clone()))
    }
}

fn purge_dead(sessions: &mut HashMap<PathBuf, Weak<MutationBroker>>) {
    sessions.retain(|_, broker| Weak::upgrade(broker).is_some());
}

/// Derives a stable canonical project identity from the canonical root.
/// The identifier is a digest handle, not a secret.
pub use flint_symbols::project::identity_for;

/// One live reference to a project session. Commands and symbol operations in
/// the same project share this lease's mutation epoch, subscriptions, and
/// validation generation.
pub struct ProjectLease {
    inner: Arc<RegistryInner>,
    canonical_root: PathBuf,
    broker: Arc<MutationBroker>,
}

impl ProjectLease {
    pub fn identity(&self) -> &CanonicalProjectIdentity {
        self.broker.identity()
    }

    pub fn canonical_root(&self) -> &Path {
        &self.canonical_root
    }

    pub fn broker(&self) -> &MutationBroker {
        &self.broker
    }

    pub fn broker_arc(&self) -> Arc<MutationBroker> {
        Arc::clone(&self.broker)
    }
}

impl Drop for ProjectLease {
    fn drop(&mut self) {
        // Remove the map entry when this was the final lease. The strong
        // count is still one during Drop (this lease's own handle), so the
        // final-lease condition is count == 1.
        if Arc::strong_count(&self.broker) == 1 {
            let mut sessions = self.inner.sessions.lock().unwrap();
            if sessions
                .get(&self.canonical_root)
                .and_then(Weak::upgrade)
                .map(|current| Arc::ptr_eq(&current, &self.broker))
                .unwrap_or(false)
            {
                sessions.remove(&self.canonical_root);
            }
        }
    }
}
