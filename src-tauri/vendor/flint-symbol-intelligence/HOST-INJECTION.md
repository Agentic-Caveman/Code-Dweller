# Host workspace injection and prepared-rename export

Dev-local vendor patch on top of the pinned `f14b557` source (see
`UPSTREAM-SHA256.json`). Two additive seams, both inert by default.

## 1. `SymbolSessionProvider::workspace_reader` / `workspace_mutator`

`crates/flint-runtime/src/symbols.rs`

Both are default methods returning `None`, so every existing implementor
(`LocalSymbolSessions`, the app's `ComponentSessions`) keeps the standalone
behavior without changes.

- `workspace_reader(project) -> Option<Arc<dyn SymbolWorkspaceReader>>`
  - `Some`: the reader becomes `SessionServices.workspace` for every
    `LanguageSession` of that project, so all session source reads
    (`LanguageSession::read_versioned`, document decoding, mutation re-reads)
    go through the host hook. A host wrapper that re-checks its own guards on
    each `read_versioned` call re-evaluates them on every read.
  - `None`: `RuntimeSymbolWorkspaceReader` (unchanged).
  - Detection is **not** routed through this hook. `ProjectSymbols::detect()`
    keeps the separate `SymbolWorkspaceTreeReader` seam (directory listing plus
    capped marker bytes, never source bodies).
- `workspace_mutator(project) -> Option<Arc<dyn SymbolWorkspaceMutator>>`
  - `Some`: the runtime never constructs `SymbolTransactionMutator` for that
    project. The standalone durable writer — including its recovery pass over
    the runtime state root — never executes, and the host owns the write path.
  - `None`: `SymbolTransactionMutator` (unchanged).

Both hooks are consulted once per project state in
`SymbolRuntimeManager::project()`. Leases, broker epochs, process supervision
and cancellation are untouched: the hooks only replace the reader/writer
objects, not the lifecycle.

## 2. `ProjectSymbols::export_prepared_rename(plan_id, plan_hash)`

`crates/flint-runtime/src/symbols.rs` →
`crates/flint-symbols/src/rename.rs::SymbolToolEngine::export_prepared_rename`

A host-only read of one retained plan. It exists so a host can inspect the
complete outputs and then write them through its own transactional writer after
operator acceptance, instead of calling `ProjectSymbols::apply_rename` with an
auto-approved broker.

Invariants:

- **No authority.** No approval is requested, no commit happens, and the plan is
  not consumed. A prepared plan stays inert.
- **No restore.** The export never replays the on-disk activation record.
  Retained plans are memory-only, so a restore could not recover a plan; it
  could only start language servers and rewrite activation state during a call
  that is meant to be inert. An export therefore requires an already-enabled
  live state and otherwise reports `ToolsDisabled`.
- **Retained plan only.** The transaction always comes from the retained plan;
  the export never re-prepares.
- **Hash identity.** `plan_id` and `plan_hash` must match on both the plan and
  the transaction. Unknown plan → `AddressStale`; mismatch → `RenameConflict`.
- **Epoch freshness.** Pending mutations are drained, then
  `transaction.expected_epoch` must equal the current broker epoch. A mismatch
  is refused with `RenameConflict`; there is no silent retry.
- **Complete outputs.** `transaction.files[].output` is the full encoded file.
  The 4 KiB `before_preview`/`after_preview` in `WorkspaceEditPlan` are the only
  truncated fields.
- **Bounded.** The retained-plan store admits at most 16 plans and 64 MiB of
  encoded plans; per-plan limits are 500 files, 20,000 edits, 16 MiB inserted
  and 32 MiB of source read.
- **No tool exposure.** The export is a Rust method on `ProjectSymbols`; no tool
  schema, IPC command or model-facing surface was added.

`SymbolToolEngine::apply_rename`'s mutator bound is now
`M: SymbolWorkspaceMutator + ?Sized` so the runtime can pass
`&dyn SymbolWorkspaceMutator` from the injected field. Concrete callers are
unaffected.

## Tests

- `crates/flint-symbols/tests/rename_contract.rs`
  - `export_returns_complete_untruncated_outputs_and_stays_inert`
  - `export_rejects_unknown_plan_and_hash_mismatch_without_consuming`
  - `exported_transaction_carries_freshness_identity_and_stale_base_is_refused`
- `crates/flint-runtime/src/symbols.rs` (`mod host_injection_tests`)
  - `host_reader_serves_session_source_reads_and_default_stays_standalone`
  - `host_mutator_suppresses_the_default_durable_mutator`
  - `default_mutator_still_commits_when_the_host_declines`
  - `export_never_restores_disk_activation_or_starts_a_session`
