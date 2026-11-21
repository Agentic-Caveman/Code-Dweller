//! Per-project V2 mutation broker with ordered subscriptions and v1 projection.

use flint_core::{
    CanonicalProjectIdentity, MutationKind, MutationPath, MutationSourceClass,
    WorkspaceMutationEventV2,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::broadcast;

/// Broadcast capacity for project mutation subscriptions. A lagged subscriber
/// observes `Lagged` and must re-read state; events are never replayed.
const SUBSCRIPTION_CAPACITY: usize = 64;

pub struct MutationBroker {
    identity: CanonicalProjectIdentity,
    epoch: AtomicU64,
    event_sequence: AtomicU64,
    validation_generation: AtomicU64,
    events: broadcast::Sender<Arc<WorkspaceMutationEventV2>>,
}

impl MutationBroker {
    pub fn new(identity: CanonicalProjectIdentity) -> Self {
        let (events, _) = broadcast::channel(SUBSCRIPTION_CAPACITY);
        Self {
            identity,
            epoch: AtomicU64::new(0),
            event_sequence: AtomicU64::new(0),
            validation_generation: AtomicU64::new(0),
            events,
        }
    }

    pub fn identity(&self) -> &CanonicalProjectIdentity {
        &self.identity
    }

    /// The last published mutation epoch. Zero means no mutation yet.
    pub fn epoch(&self) -> u64 {
        self.epoch.load(Ordering::Acquire)
    }

    /// Monotonic counter bumped by every published or invalidated transaction;
    /// caches and validation state key off this generation.
    pub fn validation_generation(&self) -> u64 {
        self.validation_generation.load(Ordering::Acquire)
    }

    pub fn subscribe(&self) -> broadcast::Receiver<Arc<WorkspaceMutationEventV2>> {
        self.events.subscribe()
    }

    /// Publish one transaction event. Epochs are strictly monotonic; the
    /// validation generation advances even when a transaction reports
    /// incomplete coverage so caches invalidate broadly.
    ///
    /// `operation_id_base` is combined with the assigned epoch so concurrent
    /// publishers cannot collide on an operation identity.
    pub fn publish(
        &self,
        source_class: MutationSourceClass,
        operation_id_base: &str,
        paths: Vec<MutationPath>,
        transaction_id: Option<String>,
        complete: bool,
    ) -> WorkspaceMutationEventV2 {
        let epoch = self.epoch.fetch_add(1, Ordering::AcqRel) + 1;
        self.event_sequence.fetch_add(1, Ordering::AcqRel);
        self.validation_generation.fetch_add(1, Ordering::AcqRel);
        let event = WorkspaceMutationEventV2 {
            schema_version: 2,
            project: self.identity.clone(),
            epoch,
            operation_id: format!("{operation_id_base}{epoch}"),
            source_class,
            paths,
            transaction_id,
            complete,
        };
        let _ = self.events.send(Arc::new(event.clone()));
        event
    }

    /// Publish externally observed mutations (host watcher surface).
    ///
    /// Validates the caller's project identity against this session and can
    /// never lower the epoch because epochs only increment here.
    pub fn publish_external(
        &self,
        identity: &CanonicalProjectIdentity,
        operation_id: String,
        paths: Vec<MutationPath>,
        complete: bool,
    ) -> Result<WorkspaceMutationEventV2, String> {
        if *identity != self.identity {
            return Err(format!(
                "external mutation identity {} does not match session {}",
                identity.project_id, self.identity.project_id
            ));
        }
        Ok(self.publish(
            MutationSourceClass::Watcher,
            &operation_id,
            paths,
            None,
            complete,
        ))
    }
}

/// Project command-mutation paths into V2 records. Command execution knows
/// affected paths but not richer file identities; those stay absent rather
/// than fabricated.
pub fn command_mutation_paths(root: &Path, paths: &[PathBuf]) -> Vec<MutationPath> {
    paths
        .iter()
        .map(|path| MutationPath {
            path: path.strip_prefix(root).unwrap_or(path).to_path_buf(),
            kind: MutationKind::Modified,
            before: None,
            after: None,
            renamed_from: None,
        })
        .collect()
}
