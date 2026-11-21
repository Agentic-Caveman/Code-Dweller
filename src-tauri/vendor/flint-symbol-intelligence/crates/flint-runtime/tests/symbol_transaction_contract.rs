use flint_runtime::project::ProjectRegistry;
use flint_runtime::symbol_transaction::{
    RuntimeSymbolWorkspaceReader, SymbolTransactionFault, SymbolTransactionMutator,
};
use flint_symbols::{
    AtomicFileMutation, SymbolMutationTransaction, SymbolWorkspaceMutator,
    SymbolWorkspaceReader,
};
use std::path::{Path, PathBuf};

async fn transaction(
    root: &Path,
    lease: &flint_runtime::project::ProjectLease,
) -> SymbolMutationTransaction {
    let reader = RuntimeSymbolWorkspaceReader::new(root).unwrap();
    let a = reader.read_versioned(Path::new("src/a.rs")).await.unwrap();
    let b = reader.read_versioned(Path::new("src/b.rs")).await.unwrap();
    SymbolMutationTransaction {
        transaction_id: "rename_tx_fixture".into(),
        plan_id: "rename_plan_fixture".into(),
        plan_hash: "a".repeat(64),
        project: lease.identity().clone(),
        expected_epoch: lease.broker().epoch(),
        files: vec![
            AtomicFileMutation {
                path: PathBuf::from("src/a.rs"),
                expected_identity: Some(a.identity),
                output: b"fn renamed_a() {}\n".to_vec(),
                created: false,
            },
            AtomicFileMutation {
                path: PathBuf::from("src/b.rs"),
                expected_identity: Some(b.identity),
                output: b"fn renamed_b() {}\n".to_vec(),
                created: false,
            },
        ],
    }
}

fn workspace() -> tempfile::TempDir {
    let root = tempfile::tempdir().unwrap();
    std::fs::create_dir(root.path().join("src")).unwrap();
    std::fs::write(root.path().join("src/a.rs"), b"fn a() {}\n").unwrap();
    std::fs::write(root.path().join("src/b.rs"), b"fn b() {}\n").unwrap();
    root
}

#[tokio::test]
async fn durable_commit_updates_all_files_and_publishes_one_epoch() {
    let root = workspace();
    let state = tempfile::tempdir().unwrap();
    let registry = ProjectRegistry::new();
    let lease = registry.lease(root.path()).unwrap();
    let mut events = lease.broker().subscribe();
    let transaction = transaction(root.path(), &lease).await;
    let mutator = SymbolTransactionMutator::open(root.path(), state.path(), lease.broker_arc()).unwrap();
    let commit = mutator.commit(transaction).await.unwrap();
    assert_eq!(commit.mutation_epoch, 1);
    assert_eq!(std::fs::read(root.path().join("src/a.rs")).unwrap(), b"fn renamed_a() {}\n");
    assert_eq!(std::fs::read(root.path().join("src/b.rs")).unwrap(), b"fn renamed_b() {}\n");
    let event = events.recv().await.unwrap();
    assert_eq!(event.epoch, 1);
    assert_eq!(event.paths.len(), 2);
    assert!(state.path().join("transactions").read_dir().unwrap().next().is_none());
}

#[tokio::test]
async fn every_durable_phase_recovers_to_rollback_or_committed_state() {
    for fault in [
        SymbolTransactionFault::AfterJournal,
        SymbolTransactionFault::AfterStage,
        SymbolTransactionFault::AfterBackup,
        SymbolTransactionFault::AfterFirstActivation,
        SymbolTransactionFault::AfterCommit,
    ] {
        let root = workspace();
        let state = tempfile::tempdir().unwrap();
        let registry = ProjectRegistry::new();
        let lease = registry.lease(root.path()).unwrap();
        let transaction = transaction(root.path(), &lease).await;
        let mutator = SymbolTransactionMutator::open(root.path(), state.path(), lease.broker_arc()).unwrap();
        mutator.inject_fault(fault);
        assert!(mutator.commit(transaction.clone()).await.is_err());
        assert_eq!(
            mutator.commit(transaction).await.unwrap_err().code,
            flint_symbols::SymbolErrorCode::RenameRollbackIncomplete
        );
        drop(mutator);

        let recovered = SymbolTransactionMutator::open(root.path(), state.path(), lease.broker_arc()).unwrap();
        drop(recovered);
        if fault == SymbolTransactionFault::AfterCommit {
            assert_eq!(std::fs::read(root.path().join("src/a.rs")).unwrap(), b"fn renamed_a() {}\n");
            assert_eq!(std::fs::read(root.path().join("src/b.rs")).unwrap(), b"fn renamed_b() {}\n");
            assert_eq!(lease.broker().epoch(), 1);
        } else {
            assert_eq!(std::fs::read(root.path().join("src/a.rs")).unwrap(), b"fn a() {}\n");
            assert_eq!(std::fs::read(root.path().join("src/b.rs")).unwrap(), b"fn b() {}\n");
            assert_eq!(lease.broker().epoch(), 0);
        }
        assert!(state.path().join("transactions").read_dir().unwrap().next().is_none());
    }
}

#[tokio::test]
async fn stale_base_rejects_before_journal_or_mutation() {
    let root = workspace();
    let state = tempfile::tempdir().unwrap();
    let registry = ProjectRegistry::new();
    let lease = registry.lease(root.path()).unwrap();
    let transaction = transaction(root.path(), &lease).await;
    std::fs::write(root.path().join("src/a.rs"), b"fn externally_changed() {}\n").unwrap();
    let mutator = SymbolTransactionMutator::open(root.path(), state.path(), lease.broker_arc()).unwrap();
    let error = mutator.commit(transaction).await.unwrap_err();
    assert_eq!(error.code, flint_symbols::SymbolErrorCode::RenameConflict);
    assert_eq!(std::fs::read(root.path().join("src/b.rs")).unwrap(), b"fn b() {}\n");
}
