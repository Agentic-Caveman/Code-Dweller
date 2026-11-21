//! Standalone project-lease adapter to the reusable watcher.

use crate::project::ProjectLease;
use flint_core::WorkspaceMutationEventV2;
use flint_symbols::mutation::MutationBroker;
use flint_symbols::watcher::SymbolWorkspaceWatcher;
use std::path::Path;
use std::sync::Arc;

pub struct RuntimeSymbolWatcher(SymbolWorkspaceWatcher);

impl RuntimeSymbolWatcher {
    pub fn start(lease: &ProjectLease) -> Result<Self, notify::Error> {
        Self::start_parts(lease.identity(), lease.canonical_root(), lease.broker_arc())
    }

    pub(crate) fn start_parts(
        _project: &flint_core::CanonicalProjectIdentity,
        root: &Path,
        broker: Arc<MutationBroker>,
    ) -> Result<Self, notify::Error> {
        SymbolWorkspaceWatcher::start(root, broker).map(Self)
    }

    pub async fn next_event(&mut self) -> Option<WorkspaceMutationEventV2> {
        self.0.next_event().await
    }

    pub fn coverage_lost(&self) -> WorkspaceMutationEventV2 {
        self.0.coverage_lost()
    }
}
