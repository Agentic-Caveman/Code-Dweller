//! Standalone's Foundation v1 projection over the shared V2 mutation broker.

pub use flint_symbols::mutation::{command_mutation_paths, MutationBroker};
use flint_core::WorkspaceMutationEventV2;
use std::path::Path;

/// Deterministic v1 sink projection required by the Foundation compatibility
/// adapter.
pub fn project_to_v1(event: &WorkspaceMutationEventV2, root: &Path) -> crate::host::WorkspaceMutationEvent {
    crate::host::WorkspaceMutationEvent {
        project_root: root.to_path_buf(),
        epoch: event.epoch,
        operation_id: event.operation_id.clone(),
        paths: event
            .paths
            .iter()
            .map(|path| root.join(&path.path))
            .collect(),
        complete: event.complete,
    }
}
