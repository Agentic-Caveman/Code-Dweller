//! Local KV occupancy ledgers — backend-owned accounting for local model
//! instances, in the two physically different allocation modes:
//!
//! UNIFIED — one shared context/KV pool. There is exactly ONE live ledger per
//! loaded Unified model instance, keyed by `(server_id, load_generation)`.
//! Every Caveman session and every subagent actually routed onto that
//! instance registers as a consumer and subscribes to the same authoritative
//! numerator: the sum of all registered contributions. Per-consumer values
//! are contribution bookkeeping only; the user-facing Unified counter is
//! `occupied / capacity`, identical on every surface attached to the instance.
//!
//! RESERVED — each active agent/subagent owns its own fixed context slot.
//! There is no shared numerator: the top-level meter on a surface is THAT
//! surface's own slot occupancy, and the per-agent rows are the other
//! consumers' independent slot occupancies. Releasing a slot never moves
//! another slot's context.
//!
//! Both ledgers are mutation-driven: contributions change when the underlying
//! lifecycle changes (route onto the instance, retained/request growth,
//! compaction, actual subagent release, verified unload). Occupancy is allowed
//! — required — to go down. It is never clamped: bookkeeping that produces an
//! occupancy above capacity is surfaced as an invariant failure.

use std::collections::HashMap;

/// One consumer's contribution as exposed to the UI: which agent it belongs to
/// (a session id or the unscoped key — the frontend resolves labels), whether
/// it is a temporary worker, and its current footprint.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ConsumerOccupancy {
    pub key: String,
    pub temporary: bool,
    pub tokens: u32,
}

/// One loaded Unified instance's shared pool ledger.
#[derive(Debug, Default, Clone)]
pub(crate) struct UnifiedPoolLedger {
    capacity: u32,
    /// Caveman contributions. They persist while their retained context
    /// remains resident on this loaded instance; selecting another session
    /// never removes one.
    persistent: HashMap<String, u32>,
    /// Subagent contributions. Temporary: they survive natural completion
    /// into ReadyForReview and are removed only at the actual release
    /// lifecycle point (accept / stop / takeover).
    temporary: HashMap<String, u32>,
}

impl UnifiedPoolLedger {
    fn occupied(&self) -> u32 {
        self.persistent
            .values()
            .chain(self.temporary.values())
            .copied()
            .fold(0u32, u32::saturating_add)
    }
}

/// One loaded RESERVED-mode instance's per-slot ledger. There is no shared
/// numerator here: each consumer's slot occupancy is independent, and the
/// capacity is the same fixed context budget for every slot. This ledger
/// exists so the UI can (a) show the CURRENT surface's own slot against the
/// per-slot capacity and (b) list the other active slots — without
/// reconstructing physical ownership from incidental session genealogy.
#[derive(Debug, Default, Clone)]
pub(crate) struct ReservedSlotLedger {
    capacity_per_slot: u32,
    /// key -> (that consumer's own slot occupancy, whether it is a temporary
    /// worker). Temporariness is metadata for the UI rows, not a separate
    /// allocation class: every slot is independent either way.
    consumers: HashMap<String, (u32, bool)>,
}

impl ReservedSlotLedger {
    fn occupancy(&self, key: &str) -> Option<(u32, u32)> {
        self.consumers
            .get(key)
            .map(|(tokens, _)| (*tokens, self.capacity_per_slot))
    }

    fn breakdown(&self) -> Vec<ConsumerOccupancy> {
        let mut rows: Vec<ConsumerOccupancy> = self
            .consumers
            .iter()
            .map(|(key, (tokens, temporary))| ConsumerOccupancy {
                key: key.clone(),
                temporary: *temporary,
                tokens: *tokens,
            })
            .collect();
        rows.sort_by(|a, b| b.tokens.cmp(&a.tokens).then_with(|| a.key.cmp(&b.key)));
        rows
    }
}

#[derive(Debug, Clone)]
struct ConsumerRecord {
    server_id: String,
    generation: u64,
    temporary: bool,
    /// Which physical allocation the consumer is attached to on this slot.
    /// Registration, footprint and release are mirrored into the matching
    /// ledger only — a Unified consumer never appears in a Reserved ledger
    /// and vice versa.
    allocation: Allocation,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Allocation {
    Unified,
    Reserved,
}

#[derive(Debug, Default)]
pub(crate) struct UnifiedLedgerRegistry {
    next_generation: u64,
    /// server_id -> (generation, live ledger). At most one live generation per
    /// server slot at a time; a reload replaces both atomically.
    live: HashMap<String, (u64, UnifiedPoolLedger)>,
    /// server_id -> (generation, live reserved-slot ledger). Parallel to
    /// `live`: a slot runs either a Unified shared pool OR a Reserved set of
    /// per-slot budgets, never both.
    live_reserved: HashMap<String, (u64, ReservedSlotLedger)>,
    /// Consumer key (session id, or the unscoped bucket key) -> where its
    /// contribution lives.
    consumers: HashMap<String, ConsumerRecord>,
    /// Times contribution bookkeeping produced occupancy above capacity.
    /// Surfaced rather than clamped: an over-capacity numerator is an
    /// accounting bug, never a number to quietly render as 100%.
    pub(crate) invariant_violations: u64,
}

impl UnifiedLedgerRegistry {
    /// Mint a fresh load generation. Called on every successful inference-model
    /// load so `(server_id, load_generation)` uniquely names THIS loaded-model
    /// lifetime — `server_id` alone survives reload/replacement and names only
    /// a stable registry slot.
    pub(crate) fn mint_generation(&mut self) -> u64 {
        self.next_generation = self.next_generation.wrapping_add(1);
        // 0 is the "never loaded" sentinel on the sidecar; skip it.
        if self.next_generation == 0 {
            self.next_generation = 1;
        }
        self.next_generation
    }

    /// A Unified model instance finished loading: create its fresh, empty
    /// ledger. Any previous ledger for this slot is replaced, and consumer
    /// records pointing at an older generation are dropped — stale writes from
    /// a dead generation can never mutate or appear in the new one.
    pub(crate) fn unified_model_loaded(
        &mut self,
        server_id: &str,
        generation: u64,
        capacity: u32,
    ) {
        self.live_reserved.remove(server_id);
        self.live.insert(
            server_id.to_string(),
            (
                generation,
                UnifiedPoolLedger { capacity, ..Default::default() },
            ),
        );
        self.retain_current_consumers(server_id, generation);
    }

    /// A RESERVED-mode model instance finished loading: per-slot budgets.
    /// Same lifecycle contract as `unified_model_loaded`, mirrored.
    pub(crate) fn reserved_model_loaded(
        &mut self,
        server_id: &str,
        generation: u64,
        capacity_per_slot: u32,
    ) {
        self.live.remove(server_id);
        self.live_reserved.insert(
            server_id.to_string(),
            (
                generation,
                ReservedSlotLedger {
                    capacity_per_slot,
                    ..Default::default()
                },
            ),
        );
        self.retain_current_consumers(server_id, generation);
    }

    /// A non-local model finished loading on this slot (no local ledger of
    /// either kind), or an unclassified load replaced the previous instance.
    pub(crate) fn non_unified_model_loaded(&mut self, server_id: &str, generation: u64) {
        self.live.remove(server_id);
        self.live_reserved.remove(server_id);
        self.retain_current_consumers(server_id, generation);
    }

    fn retain_current_consumers(&mut self, server_id: &str, generation: u64) {
        self.consumers.retain(|_, record| {
            record.server_id != server_id || record.generation == generation
        });
    }

    /// The instance was verifiably unloaded (process confirmed dead): destroy
    /// its ledger and every consumer record pointing at it. Deliberately not
    /// lazy — reset correctness must not depend on the next status read.
    pub(crate) fn model_unloaded(&mut self, server_id: &str, generation: u64) {
        if self
            .live
            .get(server_id)
            .is_some_and(|(live_gen, _)| *live_gen == generation)
        {
            self.live.remove(server_id);
        }
        if self
            .live_reserved
            .get(server_id)
            .is_some_and(|(live_gen, _)| *live_gen == generation)
        {
            self.live_reserved.remove(server_id);
        }
        self.consumers
            .retain(|_, record| record.server_id != server_id);
    }

    /// Register a consumer at the moment it actually routes onto this local
    /// instance. Its own contribution starts at 0; in Unified mode the shared
    /// numerator it observes is whatever the pool already holds. Registration
    /// for anything other than the live generation is refused.
    pub(crate) fn register_consumer(
        &mut self,
        server_id: &str,
        generation: u64,
        key: &str,
        temporary: bool,
        allocation: Allocation,
    ) {
        let live_gen = match allocation {
            Allocation::Unified => self.live.get(server_id).map(|(gen, _)| *gen),
            Allocation::Reserved => self.live_reserved.get(server_id).map(|(gen, _)| *gen),
        };
        let Some(live_gen) = live_gen else {
            return;
        };
        if live_gen != generation {
            return;
        }
        self.consumers.insert(
            key.to_string(),
            ConsumerRecord {
                server_id: server_id.to_string(),
                generation,
                temporary,
                allocation,
            },
        );
        match allocation {
            Allocation::Unified => {
                let Some((_, ledger)) = self.live.get_mut(server_id) else {
                    return;
                };
                let entry = if temporary {
                    &mut ledger.temporary
                } else {
                    &mut ledger.persistent
                };
                entry.entry(key.to_string()).or_insert(0);
            }
            Allocation::Reserved => {
                let Some((_, ledger)) = self.live_reserved.get_mut(server_id) else {
                    return;
                };
                ledger
                    .consumers
                    .entry(key.to_string())
                    .or_insert((0, temporary));
            }
        }
    }

    /// Update a consumer's current footprint — `max(authoritative_context_used,
    /// live_request_tokens)` under the existing accounting semantics. Writes
    /// from a superseded generation are dropped.
    pub(crate) fn set_consumer_footprint(&mut self, key: &str, footprint: u32) {
        let Some(record) = self.consumers.get(key).cloned() else {
            return;
        };
        let mut violated = false;
        let mut occupied = 0;
        let mut capacity = 0;
        match record.allocation {
            Allocation::Unified => {
                if let Some((live_gen, ledger)) = self.live.get_mut(&record.server_id) {
                    if *live_gen == record.generation {
                        let entry = if record.temporary {
                            ledger.temporary.get_mut(key)
                        } else {
                            ledger.persistent.get_mut(key)
                        };
                        if let Some(entry) = entry {
                            *entry = footprint;
                            occupied = ledger.occupied();
                            capacity = ledger.capacity;
                            violated = occupied > capacity;
                        }
                    }
                }
            }
            Allocation::Reserved => {
                if let Some((live_gen, ledger)) = self.live_reserved.get_mut(&record.server_id) {
                    if *live_gen == record.generation {
                        if let Some((entry, _)) = ledger.consumers.get_mut(key) {
                            *entry = footprint;
                            occupied = footprint;
                            capacity = ledger.capacity_per_slot;
                            violated = occupied > capacity;
                        }
                    }
                }
            }
        }
        if violated {
            self.invariant_violations += 1;
            eprintln!(
                "[kv-ledger] INVARIANT FAILURE on '{server}': occupancy {occupied} exceeds \
                 capacity {capacity} — contribution bookkeeping is corrupt; refusing to clamp",
                server = record.server_id,
            );
        }
    }

    /// Remove a consumer's contribution at its actual release lifecycle point.
    pub(crate) fn release_consumer(&mut self, key: &str) {
        let Some(record) = self.consumers.remove(key) else {
            return;
        };
        if let Some((live_gen, ledger)) = self.live.get_mut(&record.server_id) {
            if *live_gen == record.generation {
                if record.temporary {
                    ledger.temporary.remove(key);
                } else {
                    ledger.persistent.remove(key);
                }
            }
        }
        if let Some((live_gen, ledger)) = self.live_reserved.get_mut(&record.server_id) {
            if *live_gen == record.generation {
                ledger.consumers.remove(key);
            }
        }
    }

    /// The authoritative shared numerator and capacity for the live instance
    /// loaded on `server_id`. `None` when nothing Unified is loaded there —
    /// surfaces then fall back to their own authority instead of deriving a
    /// pool figure.
    pub(crate) fn occupancy(&self, server_id: &str) -> Option<(u32, u32)> {
        let (_, ledger) = self.live.get(server_id)?;
        Some((ledger.occupied(), ledger.capacity))
    }

    /// The authoritative shared numerator and capacity for the loaded instance
    /// associated with consumer `key`. Returns `None` if the consumer is not
    /// registered on any live Unified instance.
    pub(crate) fn consumer_occupancy(&self, key: &str) -> Option<(u32, u32)> {
        let record = self.consumers.get(key)?;
        if record.allocation != Allocation::Unified {
            return None;
        }
        let (live_gen, ledger) = self.live.get(&record.server_id)?;
        if *live_gen == record.generation {
            Some((ledger.occupied(), ledger.capacity))
        } else {
            None
        }
    }

    /// The per-agent contribution rows for the loaded Unified instance that
    /// consumer `key` is attached to. `None` when the consumer is not on a
    /// live Unified pool. Sorted heaviest-first for the UI.
    pub(crate) fn consumer_breakdown(&self, key: &str) -> Option<Vec<ConsumerOccupancy>> {
        let record = self.consumers.get(key)?;
        if record.allocation != Allocation::Unified {
            return None;
        }
        let (live_gen, ledger) = self.live.get(&record.server_id)?;
        if *live_gen != record.generation {
            return None;
        }
        let mut rows: Vec<ConsumerOccupancy> = ledger
            .persistent
            .iter()
            .map(|(key, tokens)| ConsumerOccupancy {
                key: key.clone(),
                temporary: false,
                tokens: *tokens,
            })
            .chain(ledger.temporary.iter().map(|(key, tokens)| {
                ConsumerOccupancy {
                    key: key.clone(),
                    temporary: true,
                    tokens: *tokens,
                }
            }))
            .collect();
        rows.sort_by(|a, b| b.tokens.cmp(&a.tokens).then_with(|| a.key.cmp(&b.key)));
        Some(rows)
    }

    /// The CURRENT consumer's own reserved slot occupancy and the fixed
    /// per-slot capacity. `None` when the consumer is not registered on a live
    /// Reserved instance. This is the top-level meter authority in Reserved
    /// mode: a surface shows its own slot, never a shared pool figure.
    pub(crate) fn reserved_slot_occupancy(&self, key: &str) -> Option<(u32, u32)> {
        let record = self.consumers.get(key)?;
        if record.allocation != Allocation::Reserved {
            return None;
        }
        let (live_gen, ledger) = self.live_reserved.get(&record.server_id)?;
        if *live_gen == record.generation {
            ledger.occupancy(key)
        } else {
            None
        }
    }

    /// The per-agent slot rows for the loaded Reserved instance that consumer
    /// `key` is attached to. `None` when the consumer is not on a live
    /// Reserved instance. Sorted heaviest-first for the UI.
    pub(crate) fn reserved_breakdown(&self, key: &str) -> Option<Vec<ConsumerOccupancy>> {
        let record = self.consumers.get(key)?;
        if record.allocation != Allocation::Reserved {
            return None;
        }
        let (live_gen, ledger) = self.live_reserved.get(&record.server_id)?;
        if *live_gen != record.generation {
            return None;
        }
        Some(ledger.breakdown())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CAPACITY: u32 = 262_144;

    struct Pool {
        registry: UnifiedLedgerRegistry,
        generation: u64,
    }

    impl Pool {
        fn fresh() -> Self {
            let mut registry = UnifiedLedgerRegistry::default();
            let generation = registry.mint_generation();
            registry.unified_model_loaded("primary", generation, CAPACITY);
            Self { registry, generation }
        }

        fn register(&mut self, key: &str, temporary: bool) {
            self.registry.register_consumer(
                "primary",
                self.generation,
                key,
                temporary,
                Allocation::Unified,
            );
        }

        fn set(&mut self, key: &str, footprint: u32) {
            self.registry.set_consumer_footprint(key, footprint);
        }

        fn occupied(&self) -> u32 {
            self.registry.occupancy("primary").expect("live ledger").0
        }
    }

    #[test]
    fn unified_basic_lifecycle_matches_the_contract_walkthrough() {
        let mut pool = Pool::fresh();

        // Caveman A contributes 15K. All subscribers show 15K.
        pool.register("caveman-a", false);
        pool.set("caveman-a", 15_000);
        assert_eq!(pool.occupied(), 15_000);

        // Subagent A1 adds 20K temporary context. All show 35K.
        pool.register("subagent-a1", true);
        pool.set("subagent-a1", 20_000);
        assert_eq!(pool.occupied(), 35_000);

        // Caveman B joins with own 0. All still show 35K.
        pool.register("caveman-b", false);
        assert_eq!(pool.occupied(), 35_000);

        // B adds 10K. All show 45K.
        pool.set("caveman-b", 10_000);
        assert_eq!(pool.occupied(), 45_000);

        // A1 reaches ReadyForReview: NOT a release point. All remain 45K.
        assert_eq!(pool.occupied(), 45_000);

        // A1 actually releases (accept/stop/takeover). All show 25K.
        pool.registry.release_consumer("subagent-a1");
        assert_eq!(pool.occupied(), 25_000);

        // A compacts 15K -> 10K. All show 20K.
        pool.set("caveman-a", 10_000);
        assert_eq!(pool.occupied(), 20_000);
        assert_eq!(pool.registry.invariant_violations, 0);
    }

    #[test]
    fn mixed_route_child_subscribes_to_existing_pool_without_parent_inheritance() {
        let mut pool = Pool::fresh();

        // The Qwen Unified pool already holds 54K from earlier residents.
        pool.register("earlier-resident", false);
        pool.set("earlier-resident", 54_000);

        // An Opus Caveman spawns a Qwen Unified child. The child's OWN
        // contribution begins at 0 but its displayed Unified counter is the
        // live pool value; the Opus parent's Frontier counter is untouched
        // (it simply has no entry in this ledger).
        pool.register("qwen-child-of-opus", true);
        assert_eq!(pool.occupied(), 54_000);
        assert_eq!(
            pool.registry.occupancy("primary"),
            Some((54_000, CAPACITY))
        );
        assert_eq!(pool.registry.occupancy("opus-frontier"), None);

        // Reverse case: a child routed to a different authority never sees or
        // inherits this pool's numerator.
        assert_eq!(pool.registry.occupancy("some-other-instance"), None);
    }

    #[test]
    fn session_switch_keeps_the_previous_caveman_contribution() {
        let mut pool = Pool::fresh();

        pool.register("caveman-a", false);
        pool.set("caveman-a", 15_000);
        assert_eq!(pool.occupied(), 15_000);

        // Switching selection to B does nothing to A's ledger entry.
        pool.register("caveman-b", false);
        assert_eq!(pool.occupied(), 15_000);

        // B adds 10K of its own. Pool becomes 25K.
        pool.set("caveman-b", 10_000);
        assert_eq!(pool.occupied(), 25_000);
    }

    #[test]
    fn unload_then_reload_mints_a_new_generation_and_fresh_ledger() {
        let mut registry = UnifiedLedgerRegistry::default();
        let old_generation = registry.mint_generation();
        registry.unified_model_loaded("primary", old_generation, CAPACITY);
        registry.register_consumer("primary", old_generation, "caveman-a", false, Allocation::Unified);
        registry.set_consumer_footprint("caveman-a", 15_000);
        assert_eq!(registry.occupancy("primary"), Some((15_000, CAPACITY)));

        // Verified unload destroys the ledger deterministically.
        registry.model_unloaded("primary", old_generation);
        assert_eq!(registry.occupancy("primary"), None);

        // Reload mints a NEW generation with a fresh, empty ledger.
        let new_generation = registry.mint_generation();
        assert_ne!(new_generation, old_generation);
        registry.unified_model_loaded("primary", new_generation, CAPACITY);
        assert_eq!(registry.occupancy("primary"), Some((0, CAPACITY)));

        // Stale writes from the old generation cannot mutate the new ledger…
        registry.set_consumer_footprint("caveman-a", 99_999);
        assert_eq!(registry.occupancy("primary"), Some((0, CAPACITY)));
        // …and stale registrations are refused too.
        registry.register_consumer("primary", old_generation, "ghost", false, Allocation::Unified);
        registry.set_consumer_footprint("ghost", 50_000);
        assert_eq!(registry.occupancy("primary"), Some((0, CAPACITY)));
    }

    #[test]
    fn non_unified_load_replaces_the_unified_ledger_for_that_slot() {
        let mut registry = UnifiedLedgerRegistry::default();
        let generation = registry.mint_generation();
        registry.unified_model_loaded("primary", generation, CAPACITY);
        registry.register_consumer("primary", generation, "caveman-a", false, Allocation::Unified);
        registry.set_consumer_footprint("caveman-a", 15_000);
        assert_eq!(registry.occupancy("primary"), Some((15_000, CAPACITY)));

        // The slot is replaced with a Reserved-mode model: no Unified ledger.
        let next = registry.mint_generation();
        registry.non_unified_model_loaded("primary", next);
        assert_eq!(registry.occupancy("primary"), None);
        assert_eq!(registry.consumers.len(), 0);
    }

    #[test]
    fn over_capacity_bookkeeping_is_surfaced_not_clamped() {
        let mut pool = Pool::fresh();
        pool.register("caveman-a", false);
        pool.register("caveman-b", false);

        // Duplicate/stale double-booking pushes bookkeeping past capacity.
        pool.set("caveman-a", 200_000);
        pool.set("caveman-b", 200_000);

        // The numerator is NOT clamped to capacity…
        assert_eq!(pool.occupied(), 400_000);
        // …the invariant failure is recorded and logged instead.
        assert_eq!(pool.registry.invariant_violations, 1);
    }

    #[test]
    fn releasing_an_unknown_or_stale_consumer_is_a_no_op() {
        let mut pool = Pool::fresh();
        pool.register("caveman-a", false);
        pool.set("caveman-a", 15_000);
        pool.registry.release_consumer("never-registered");
        assert_eq!(pool.occupied(), 15_000);
        // Double release is safe.
        pool.registry.release_consumer("caveman-a");
        pool.registry.release_consumer("caveman-a");
        assert_eq!(pool.occupied(), 0);
    }

    // -----------------------------------------------------------------
    // RESERVED — physically different allocation: per-slot budgets, no
    // shared numerator.
    // -----------------------------------------------------------------

    const SLOT_CAPACITY: u32 = 90_112;

    struct ReservedPool {
        registry: UnifiedLedgerRegistry,
        generation: u64,
    }

    impl ReservedPool {
        fn fresh() -> Self {
            let mut registry = UnifiedLedgerRegistry::default();
            let generation = registry.mint_generation();
            registry.reserved_model_loaded("primary", generation, SLOT_CAPACITY);
            Self { registry, generation }
        }

        fn register(&mut self, key: &str, temporary: bool) {
            self.registry.register_consumer(
                "primary",
                self.generation,
                key,
                temporary,
                Allocation::Reserved,
            );
        }

        fn set(&mut self, key: &str, footprint: u32) {
            self.registry.set_consumer_footprint(key, footprint);
        }
    }

    /// Each active agent's slot occupancy is independent: one worker growing
    /// never moves another worker's slot, and no shared numerator exists.
    #[test]
    fn reserved_slots_stay_independent() {
        let mut pool = ReservedPool::fresh();
        pool.register("caveman", false);
        pool.register("worker-1", true);
        pool.register("worker-2", true);

        pool.set("caveman", 73_000);
        pool.set("worker-1", 41_000);
        pool.set("worker-2", 33_000);

        assert_eq!(
            pool.registry.reserved_slot_occupancy("caveman"),
            Some((73_000, SLOT_CAPACITY))
        );
        assert_eq!(
            pool.registry.reserved_slot_occupancy("worker-1"),
            Some((41_000, SLOT_CAPACITY))
        );
        assert_eq!(
            pool.registry.reserved_slot_occupancy("worker-2"),
            Some((33_000, SLOT_CAPACITY))
        );

        // worker-1 grows: nobody else's slot moves.
        pool.set("worker-1", 55_000);
        assert_eq!(
            pool.registry.reserved_slot_occupancy("caveman"),
            Some((73_000, SLOT_CAPACITY))
        );
        assert_eq!(
            pool.registry.reserved_slot_occupancy("worker-1"),
            Some((55_000, SLOT_CAPACITY))
        );

        // There is no shared numerator in reserved mode.
        assert_eq!(pool.registry.occupancy("primary"), None);
        assert_eq!(pool.registry.consumer_occupancy("caveman"), None);
    }

    /// Releasing a reserved worker frees exactly its slot; other active slots
    /// do NOT inherit the released context (that is the whole point of the
    /// reservation, and what a shared-pool bookkeeping would get wrong).
    #[test]
    fn releasing_a_reserved_worker_frees_only_its_slot() {
        let mut pool = ReservedPool::fresh();
        pool.register("caveman", false);
        pool.register("worker-1", true);
        pool.register("worker-2", true);
        pool.set("caveman", 73_000);
        pool.set("worker-1", 41_000);
        pool.set("worker-2", 33_000);

        // ReadyForReview is not a release point: occupancy holds.
        assert_eq!(
            pool.registry.reserved_slot_occupancy("worker-1"),
            Some((41_000, SLOT_CAPACITY))
        );

        // Actual release (accept/stop/takeover): worker-1's slot is freed and
        // can later be assigned to another worker. worker-2 keeps 33K and
        // caveman keeps 73K — neither inherits worker-1's 41K.
        pool.registry.release_consumer("worker-1");
        assert_eq!(pool.registry.reserved_slot_occupancy("worker-1"), None);
        assert_eq!(
            pool.registry.reserved_slot_occupancy("worker-2"),
            Some((33_000, SLOT_CAPACITY))
        );
        assert_eq!(
            pool.registry.reserved_slot_occupancy("caveman"),
            Some((73_000, SLOT_CAPACITY))
        );

        // A later worker assigned to the freed slot starts empty.
        pool.register("worker-3", true);
        assert_eq!(
            pool.registry.reserved_slot_occupancy("worker-3"),
            Some((0, SLOT_CAPACITY))
        );
    }

    /// The breakdown the UI renders: heaviest-first rows per active slot,
    /// released rows gone.
    #[test]
    fn reserved_breakdown_lists_active_slots_without_shared_total() {
        let mut pool = ReservedPool::fresh();
        pool.register("caveman", false);
        pool.register("worker-1", true);
        pool.set("caveman", 73_000);
        pool.set("worker-1", 41_000);

        let rows = pool.registry.reserved_breakdown("caveman").expect("rows");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].key, "caveman");
        assert_eq!(rows[0].tokens, 73_000);
        assert_eq!(rows[1].key, "worker-1");
        assert_eq!(rows[1].tokens, 41_000);
        assert!(rows.iter().any(|row| row.temporary));
        assert!(rows.iter().any(|row| !row.temporary));

        pool.registry.release_consumer("worker-1");
        let rows = pool.registry.reserved_breakdown("caveman").expect("rows");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].key, "caveman");
    }

    /// A Unified consumer and a Reserved consumer never leak into each
    /// other's ledgers, and a mode swap at reload destroys the old ledger.
    #[test]
    fn allocation_modes_never_share_ledegers() {
        let mut registry = UnifiedLedgerRegistry::default();
        let unified_gen = registry.mint_generation();
        registry.unified_model_loaded("primary", unified_gen, CAPACITY);
        registry.register_consumer("primary", unified_gen, "caveman-a", false, Allocation::Unified);
        registry.set_consumer_footprint("caveman-a", 15_000);
        assert_eq!(registry.occupancy("primary"), Some((15_000, CAPACITY)));
        assert_eq!(registry.reserved_slot_occupancy("caveman-a"), None);

        // Reload as RESERVED: the unified ledger dies, consumers of the dead
        // generation are dropped, and the reserved ledger starts empty.
        let reserved_gen = registry.mint_generation();
        registry.reserved_model_loaded("primary", reserved_gen, SLOT_CAPACITY);
        assert_eq!(registry.occupancy("primary"), None);
        assert_eq!(registry.consumer_occupancy("caveman-a"), None);
        assert_eq!(registry.consumers.len(), 0);

        registry.register_consumer("primary", reserved_gen, "caveman-a", false, Allocation::Reserved);
        registry.set_consumer_footprint("caveman-a", 20_000);
        assert_eq!(
            registry.reserved_slot_occupancy("caveman-a"),
            Some((20_000, SLOT_CAPACITY))
        );
    }

    /// UNIFIED: releasing a worker returns its contribution to the shared
    /// pool — visible to every attached surface.
    #[test]
    fn unified_release_returns_contribution_to_the_shared_pool() {
        let mut pool = Pool::fresh();
        pool.register("caveman-a", false);
        pool.set("caveman-a", 33_000);
        pool.register("worker-1", true);
        pool.set("worker-1", 41_000);
        assert_eq!(pool.occupied(), 74_000);

        pool.registry.release_consumer("worker-1");
        assert_eq!(pool.occupied(), 33_000);

        // Breakdown rows match the shared numerator.
        let rows = pool.registry.consumer_breakdown("caveman-a").expect("rows");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].tokens, 33_000);
        assert_eq!(rows.iter().map(|row| row.tokens).sum::<u32>(), 33_000);
    }
}
