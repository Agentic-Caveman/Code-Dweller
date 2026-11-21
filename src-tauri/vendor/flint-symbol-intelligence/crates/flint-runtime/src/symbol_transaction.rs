//! Durable standalone semantic-rename mutation adapter.

use crate::filesystem::{FileSystem, TransactionFault};
use crate::mutation::MutationBroker;
use async_trait::async_trait;
use flint_core::{MutationKind, MutationPath, MutationSourceClass};
use flint_symbols::{
    SymbolError, SymbolErrorCode, SymbolMutationCommit, SymbolMutationTransaction,
    SymbolWorkspaceMutator, SymbolWorkspaceReader, VersionedFile,
};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

pub use crate::filesystem::TransactionFault as SymbolTransactionFault;

#[derive(Clone)]
pub struct RuntimeSymbolWorkspaceReader {
    filesystem: FileSystem,
}

impl RuntimeSymbolWorkspaceReader {
    pub fn new(project_root: &Path) -> Result<Self, SymbolError> {
        Ok(Self {
            filesystem: FileSystem::new(project_root).map_err(runtime_error)?,
        })
    }
}

#[async_trait]
impl SymbolWorkspaceReader for RuntimeSymbolWorkspaceReader {
    async fn read_versioned(&self, path: &Path) -> Result<VersionedFile, SymbolError> {
        self.filesystem.read_symbol_file(path).map_err(runtime_error)
    }
}

pub struct SymbolTransactionMutator {
    filesystem: FileSystem,
    state_root: PathBuf,
    broker: Arc<MutationBroker>,
    fault: Mutex<Option<TransactionFault>>,
    blocked: AtomicBool,
}

impl SymbolTransactionMutator {
    pub fn open(
        project_root: &Path,
        state_root: &Path,
        broker: Arc<MutationBroker>,
    ) -> Result<Self, SymbolError> {
        let filesystem = FileSystem::new(project_root).map_err(runtime_error)?;
        let state_root = crate::filesystem::canonicalize_or_create(state_root).map_err(|error| {
            SymbolError::new(SymbolErrorCode::RenameCommitFailed, error.to_string())
        })?;
        if state_root.starts_with(filesystem.root()) || filesystem.root().starts_with(&state_root) {
            return Err(SymbolError::new(
                SymbolErrorCode::RenameCommitFailed,
                "transaction state must be outside the project boundary",
            ));
        }
        let mutator = Self {
            filesystem,
            state_root,
            broker,
            fault: Mutex::new(None),
            blocked: AtomicBool::new(false),
        };
        let recovered = mutator.filesystem.recover_symbol_transactions(&mutator.state_root).map_err(|_| {
            mutator.blocked.store(true, Ordering::Release);
            SymbolError::new(SymbolErrorCode::RenameRollbackIncomplete, "durable rename recovery is incomplete")
        })?;
        mutator.publish_recovered(recovered);
        Ok(mutator)
    }

    pub fn inject_fault(&self, fault: SymbolTransactionFault) {
        *self.fault.lock().unwrap() = Some(fault);
    }

    pub fn recover(&self) -> Result<(), SymbolError> {
        match self.filesystem.recover_symbol_transactions(&self.state_root) {
            Ok(recovered) => {
                self.publish_recovered(recovered);
                self.blocked.store(false, Ordering::Release);
                Ok(())
            }
            Err(error) => {
                self.blocked.store(true, Ordering::Release);
                Err(SymbolError::new(SymbolErrorCode::RenameRollbackIncomplete, error.message))
            }
        }
    }

    fn publish_recovered(&self, recovered: Vec<crate::filesystem::RecoveredTransaction>) {
        for recovered in recovered {
            let paths = recovered
                .files
                .iter()
                .map(|file| MutationPath {
                    path: file.path.clone(),
                    kind: if file.before.is_some() { MutationKind::Modified } else { MutationKind::Created },
                    before: file.before.clone(),
                    after: Some(file.after.clone()),
                    renamed_from: None,
                })
                .collect();
            self.broker.publish(
                MutationSourceClass::SemanticRename,
                "semantic-rename-recovered-",
                paths,
                Some(recovered.transaction.transaction_id),
                true,
            );
        }
    }
}

#[async_trait]
impl SymbolWorkspaceMutator for SymbolTransactionMutator {
    async fn commit(&self, transaction: SymbolMutationTransaction) -> Result<SymbolMutationCommit, SymbolError> {
        if self.blocked.load(Ordering::Acquire) {
            return Err(SymbolError::new(
                SymbolErrorCode::RenameRollbackIncomplete,
                "rename is blocked pending durable recovery",
            ));
        }
        if transaction.project != *self.broker.identity() || transaction.expected_epoch != self.broker.epoch() {
            return Err(SymbolError::new(SymbolErrorCode::RenameConflict, "project identity or mutation epoch changed"));
        }
        let fault = self.fault.lock().unwrap().take();
        let injected = fault.is_some();
        let committed = self.filesystem.commit_symbol_transaction(&self.state_root, &transaction, fault);
        let committed = committed.map_err(|error| {
                if injected || error.code == flint_core::ErrorCode::CleanupFailed {
                    self.blocked.store(true, Ordering::Release);
                }
                let code = if error.code == flint_core::ErrorCode::PolicyDenied {
                    SymbolErrorCode::RenameConflict
                } else if error.code == flint_core::ErrorCode::CleanupFailed {
                    SymbolErrorCode::RenameRollbackIncomplete
                } else {
                    SymbolErrorCode::RenameCommitFailed
                };
                SymbolError::new(code, error.message)
            })?;
        let paths = committed
            .iter()
            .map(|file| MutationPath {
                path: file.path.clone(),
                kind: if file.before.is_some() { MutationKind::Modified } else { MutationKind::Created },
                before: file.before.clone(),
                after: Some(file.after.clone()),
                renamed_from: None,
            })
            .collect();
        let event = self.broker.publish(
            MutationSourceClass::SemanticRename,
            "semantic-rename-",
            paths,
            Some(transaction.transaction_id.clone()),
            true,
        );
        Ok(SymbolMutationCommit {
            transaction_id: transaction.transaction_id,
            mutation_epoch: event.epoch,
            files: committed,
        })
    }
}

fn runtime_error(error: flint_core::FlintError) -> SymbolError {
    SymbolError::new(SymbolErrorCode::SourceUnreadable, error.message)
}
