//! Admission control for local llama-server processes.
//!
//! This module deliberately contains no process or async lifecycle code.  It
//! owns the short critical sections that decide whether a request can share a
//! healthy server, whether a second server may be started, and whether a claim
//! can be released by the same owner that acquired it.  Process startup and
//! health checks happen in `sidecar.rs` after a reservation has been made.

use std::collections::HashMap;
use std::fmt;
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

use serde::{Deserialize, Serialize};

pub const LOCAL_MODEL_CAPACITY_EXHAUSTED: &str = "LOCAL_MODEL_CAPACITY_EXHAUSTED";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalServerConfig {
    pub model_id: String,
    pub context_max: u32,
    pub parallel_slots: u32,
    pub estimated_vram_mib: u64,
    /// §7.1 — the KV mode this server was started with. Recorded per server
    /// because it decides what `context_max` means: a unified pool is shared
    /// across sequences, while reserved-per-slot divides it. A pool entry that
    /// does not carry the mode cannot say which of the two its numbers describe.
    pub kv_unified: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum SlotOwner {
    Caveman {
        session_id: String,
        active_request_id: Option<String>,
        required_context: u32,
    },
    Subagent {
        run_session_id: String,
        parent_session_id: String,
        active_request_id: Option<String>,
        required_context: u32,
    },
}

impl SlotOwner {
    pub fn session_id(&self) -> &str {
        match self {
            SlotOwner::Caveman { session_id, .. } => session_id,
            SlotOwner::Subagent { run_session_id, .. } => run_session_id,
        }
    }


    pub fn active_request_id(&self) -> Option<&str> {
        match self {
            SlotOwner::Caveman { active_request_id, .. } => active_request_id.as_deref(),
            SlotOwner::Subagent { active_request_id, .. } => active_request_id.as_deref(),
        }
    }

    pub fn is_active_inferring(&self) -> bool {
        self.active_request_id().is_some()
    }

    pub fn is_subagent(&self) -> bool {
        matches!(self, SlotOwner::Subagent { .. })
    }

    pub fn required_context(&self) -> u32 {
        match self {
            SlotOwner::Caveman { required_context, .. } => *required_context,
            SlotOwner::Subagent { required_context, .. } => *required_context,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SlotState {
    Free,
    Occupied(SlotOwner),
}

impl SlotState {
    pub fn is_free(&self) -> bool {
        matches!(self, SlotState::Free)
    }

    pub fn owner(&self) -> Option<&SlotOwner> {
        match self {
            SlotState::Free => None,
            SlotState::Occupied(owner) => Some(owner),
        }
    }

    pub fn owner_mut(&mut self) -> Option<&mut SlotOwner> {
        match self {
            SlotState::Free => None,
            SlotState::Occupied(owner) => Some(owner),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapacityClaim {
    pub request_id: String,
    pub session_id: Option<String>,
    pub required_context: u32,
    #[serde(default)]
    pub is_subagent: bool,
    #[serde(default)]
    pub slot_idx: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalServerEntry {
    pub server_id: String,
    pub endpoint: String,
    pub config: LocalServerConfig,
    pub healthy: bool,
    pub slots: Vec<SlotState>,
    pub load_generation: u64,
}

impl LocalServerEntry {
    pub fn claim_before_registration(
        &mut self,
        request_id: &str,
        session_id: Option<&str>,
        required_context: u32,
        is_subagent: bool,
    ) -> Option<ServerCapacityClaim> {
        if !self.healthy || required_context > self.config.context_max {
            return None;
        }
        let free_idx = self.find_first_free_slot()?;
        let owner = if is_subagent {
            SlotOwner::Subagent {
                run_session_id: session_id.unwrap_or_default().to_string(),
                parent_session_id: String::new(),
                active_request_id: Some(request_id.to_string()),
                required_context,
            }
        } else {
            SlotOwner::Caveman {
                session_id: session_id.unwrap_or_default().to_string(),
                active_request_id: Some(request_id.to_string()),
                required_context,
            }
        };
        self.slots[free_idx] = SlotState::Occupied(owner);
        Some(ServerCapacityClaim {
            server_id: self.server_id.clone(),
            slot_idx: free_idx as u32,
            request_id: request_id.to_string(),
            session_id: session_id.map(str::to_string),
            is_subagent,
        })
    }

    #[cfg(test)]
    pub fn new(server_id: impl Into<String>, endpoint: impl Into<String>, config: LocalServerConfig) -> Self {
        Self::new_with_generation(server_id, endpoint, config, 1)
    }

    pub fn new_with_generation(
        server_id: impl Into<String>,
        endpoint: impl Into<String>,
        config: LocalServerConfig,
        load_generation: u64,
    ) -> Self {
        let parallel = config.parallel_slots.max(1) as usize;
        Self {
            server_id: server_id.into(),
            endpoint: endpoint.into(),
            config,
            healthy: true,
            slots: vec![SlotState::Free; parallel],
            load_generation,
        }
    }

    /// Total discrete slots currently owned on this server (persistent Caveman sessions + persistent Subagents).
    pub fn owned_slots(&self) -> usize {
        self.slots.iter().filter(|s| !s.is_free()).count()
    }

    /// Total slots currently performing active inference (generating tokens).
    pub fn active_inference_count(&self) -> usize {
        self.slots
            .iter()
            .filter(|s| s.owner().is_some_and(|o| o.is_active_inferring()))
            .count()
    }

    /// True when at least one slot is actively generating tokens.
    pub fn has_active_inference(&self) -> bool {
        self.active_inference_count() > 0
    }

    /// Find an existing slot owned by this session.
    pub fn find_owned_slot(&self, is_subagent: bool, session_id: Option<&str>) -> Option<usize> {
        let sid = session_id?;
        if sid.trim().is_empty() {
            return None;
        }
        self.slots.iter().position(|s| {
            s.owner().is_some_and(|owner| {
                !owner.session_id().trim().is_empty()
                    && owner.session_id() == sid
                    && owner.is_subagent() == is_subagent
            })
        })
    }

    /// Find the first available free slot index.
    pub fn find_first_free_slot(&self) -> Option<usize> {
        self.slots.iter().position(|s| s.is_free())
    }

}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerCapacityClaim {
    pub server_id: String,
    pub slot_idx: u32,
    pub request_id: String,
    pub session_id: Option<String>,
    pub is_subagent: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewServerReservation {
    pub server_id: String,
    pub config: LocalServerConfig,
    reserved_vram_mib: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalCapacityError {
    pub model_id: String,
    pub required_context: u32,
    pub required_vram_mib: u64,
    pub active_claims: usize,
    pub available_vram_mib: Option<u64>,
}

impl fmt::Display for LocalCapacityError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{LOCAL_MODEL_CAPACITY_EXHAUSTED}: model={} requires context={} (~{} MiB VRAM), but only {:?} MiB VRAM is available across {} active claims",
            self.model_id,
            self.required_context,
            self.required_vram_mib,
            self.available_vram_mib,
            self.active_claims,
        )
    }
}

impl std::error::Error for LocalCapacityError {}

#[derive(Default)]
struct PoolState {
    servers: HashMap<String, LocalServerEntry>,
    retire_when_idle: std::collections::HashSet<String>,
    next_server_id: u64,
    available_vram_mib: Option<u64>,
    reserved_vram_mib: u64,
    loading_models: HashMap<String, String>,
}

/// Process-independent local server admission pool.
pub struct LocalServerPool {
    inner: Mutex<PoolState>,
    pub capacity_freed: Arc<Notify>,
}

impl Default for LocalServerPool {
    fn default() -> Self {
        Self {
            inner: Mutex::new(PoolState::default()),
            capacity_freed: Arc::new(Notify::new()),
        }
    }
}

impl LocalServerPool {
    pub fn set_available_vram(&self, available_vram_mib: Option<u64>) {
        let mut state = self.inner.lock().unwrap();
        state.available_vram_mib = available_vram_mib;
    }

    pub fn upsert_server(&self, mut entry: LocalServerEntry) {
        let mut state = self.inner.lock().unwrap();
        // A startup callback can observe readiness before the reservation
        // owner commits. Publishing now could expose slots that commit resets.
        if state.loading_models.get(&entry.config.model_id) == Some(&entry.server_id) {
            return;
        }
        state.retire_when_idle.remove(&entry.server_id);
        if let Some(existing) = state.servers.get(&entry.server_id) {
            if existing.load_generation == entry.load_generation {
                entry.slots = existing.slots.clone();
                if entry.slots.len() != entry.config.parallel_slots.max(1) as usize {
                    entry.slots.resize(entry.config.parallel_slots.max(1) as usize, SlotState::Free);
                }
            } else {
                // New load generation on same server_id: start with fresh free slots
                entry.slots = vec![SlotState::Free; entry.config.parallel_slots.max(1) as usize];
            }
        }
        state.servers.insert(entry.server_id.clone(), entry);
        self.capacity_freed.notify_waiters();
    }

    pub fn remove_server(&self, server_id: &str) -> bool {
        let mut state = self.inner.lock().unwrap();
        let Some(entry) = state.servers.get(server_id) else {
            return false;
        };
        if entry.has_active_inference() {
            return false;
        }
        state.retire_when_idle.remove(server_id);
        state.servers.remove(server_id).is_some()
    }

    pub fn mark_unhealthy(&self, server_id: &str) {
        let changed = {
            let mut state = self.inner.lock().unwrap();
            if let Some(entry) = state.servers.get_mut(server_id) {
                let was_healthy = entry.healthy;
                entry.healthy = false;
                was_healthy
            } else {
                false
            }
        };
        if changed {
            // Requests waiting for a slot on a now-dead server must recheck
            // admission instead of waiting indefinitely for a slot release.
            self.capacity_freed.notify_waiters();
        }
    }

    /// Atomically close admission to one exact runtime, but only after every
    /// slot owner has gone. Generation matching prevents a delayed Pulse
    /// finalizer from touching a replacement loaded under the same server id.
    pub fn mark_runtime_unhealthy_if_ownerless(
        &self,
        server_id: &str,
        load_generation: u64,
    ) -> bool {
        let mut state = self.inner.lock().unwrap();
        let Some(entry) = state.servers.get_mut(server_id) else {
            return false;
        };
        if entry.load_generation != load_generation || entry.owned_slots() != 0 {
            return false;
        }
        entry.healthy = false;
        true
    }

    pub fn active_claims_for(&self, server_id: &str) -> Vec<CapacityClaim> {
        let mut claims = self
            .inner
            .lock()
            .unwrap()
            .servers
            .get(server_id)
            .map(|entry| {
                entry
                    .slots
                    .iter()
                    .enumerate()
                    .filter_map(|(idx, s)| {
                        s.owner().map(|owner| CapacityClaim {
                            request_id: owner.active_request_id().unwrap_or_default().to_string(),
                            session_id: Some(owner.session_id().to_string()),
                            required_context: owner.required_context(),
                            is_subagent: owner.is_subagent(),
                            slot_idx: idx as u32,
                        })
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        claims.sort_by(|left, right| left.slot_idx.cmp(&right.slot_idx));
        claims
    }

    /// One atomic view of resident generations and currently active slots.
    /// Persistent idle owners do not constitute active inference.
    pub(crate) fn resident_activity(&self) -> Vec<(String, u64, usize)> {
        let state=self.inner.lock().unwrap();
        let mut residents:Vec<_>=state.servers.values().filter(|entry|entry.healthy)
            .map(|entry|(entry.server_id.clone(),entry.load_generation,
                entry.slots.iter().filter_map(|slot|slot.owner()).filter(|owner|owner.is_active_inferring()).count()))
            .collect();
        residents.sort_by(|a,b|a.0.cmp(&b.0));
        residents
    }

    pub fn available_vram_mib(&self) -> Option<u64> {
        let state = self.inner.lock().unwrap();
        state
            .available_vram_mib
            .map(|value| value.saturating_sub(state.reserved_vram_mib))
    }

    pub fn retire_if_idle(&self, server_id: &str) -> bool {
        let mut state = self.inner.lock().unwrap();
        let Some(entry) = state.servers.get(server_id) else {
            return false;
        };
        if !entry.has_active_inference() {
            state.retire_when_idle.remove(server_id);
            state.servers.remove(server_id).is_some()
        } else {
            false
        }
    }

    pub fn retire_when_idle(&self, server_id: &str) -> bool {
        let mut state = self.inner.lock().unwrap();
        if let Some(entry) = state.servers.get(server_id) {
            if !entry.has_active_inference() {
                state.servers.remove(server_id);
            } else {
                state.retire_when_idle.insert(server_id.to_string());
            }
            true
        } else {
            false
        }
    }

    pub fn cancel_retire_when_idle(&self, server_id: &str) {
        let mut state = self.inner.lock().unwrap();
        state.retire_when_idle.remove(server_id);
    }

    #[allow(dead_code)]
    pub fn server_ids(&self) -> Vec<String> {
        let mut ids = self
            .inner
            .lock()
            .unwrap()
            .servers
            .keys()
            .cloned()
            .collect::<Vec<_>>();
        ids.sort();
        ids
    }

    /// Claim an indexed execution slot on a healthy server running the exact same model.
    /// - Caveman session reuses its already-owned slot index, or claims the lowest free slot index.
    /// - Subagent reuses its already-owned slot index (e.g. on correction), or claims the lowest free slot index.
    /// No lock is held after this method returns.
    pub fn claim_compatible_server(
        &self,
        model_id: &str,
        request_id: &str,
        session_id: Option<&str>,
        required_context: u32,
        is_subagent: bool,
    ) -> Result<Option<ServerCapacityClaim>, LocalCapacityError> {
        let mut state = self.inner.lock().unwrap();
        if state.loading_models.contains_key(model_id) {
            return Ok(None);
        }
        let mut server_ids: Vec<String> = state.servers.keys().cloned().collect();
        server_ids.sort();

        // 1. First pass: check if any server already has an owned slot for this session
        for srv_id in &server_ids {
            let entry = state.servers.get_mut(srv_id).unwrap();
            if entry.config.model_id != model_id || !entry.healthy {
                continue;
            }

            if let Some(owned_idx) = entry.find_owned_slot(is_subagent, session_id) {
                if let Some(owner) = entry.slots[owned_idx].owner_mut() {
                    // The session owns this slot across turns, but only one
                    // request can use its KV state at a time. A background
                    // title racing the foreground turn must wait, not replace
                    // the foreground request id (which would break release).
                    if owner.active_request_id().is_some() {
                        return Ok(None);
                    }
                    match owner {
                        SlotOwner::Caveman { active_request_id, required_context: req_ctx, .. } => {
                            *active_request_id = Some(request_id.to_string());
                            *req_ctx = required_context;
                        }
                        SlotOwner::Subagent { active_request_id, required_context: req_ctx, .. } => {
                            *active_request_id = Some(request_id.to_string());
                            *req_ctx = required_context;
                        }
                    }
                }
                let claimed_server_id = entry.server_id.clone();
                let claimed_gen = entry.load_generation;
                if !is_subagent {
                    if let Some(sid) = session_id {
                        for (other_srv_id, other_entry) in state.servers.iter_mut() {
                            if other_srv_id != &claimed_server_id || other_entry.load_generation != claimed_gen {
                                for slot in &mut other_entry.slots {
                                    if let Some(owner) = slot.owner() {
                                        if owner.session_id() == sid && !owner.is_subagent() {
                                            *slot = SlotState::Free;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                return Ok(Some(ServerCapacityClaim {
                    server_id: claimed_server_id,
                    slot_idx: owned_idx as u32,
                    request_id: request_id.to_string(),
                    session_id: session_id.map(str::to_string),
                    is_subagent,
                }));
            }
        }

        // 2. Second pass: claim first free slot on compatible servers in deterministic order
        for srv_id in &server_ids {
            let entry = state.servers.get_mut(srv_id).unwrap();
            if entry.config.model_id != model_id || !entry.healthy {
                continue;
            }

            if let Some(free_idx) = entry.find_first_free_slot() {
                let owner = if is_subagent {
                    SlotOwner::Subagent {
                        run_session_id: session_id.unwrap_or_default().to_string(),
                        parent_session_id: String::new(),
                        active_request_id: Some(request_id.to_string()),
                        required_context,
                    }
                } else {
                    SlotOwner::Caveman {
                        session_id: session_id.unwrap_or_default().to_string(),
                        active_request_id: Some(request_id.to_string()),
                        required_context,
                    }
                };
                entry.slots[free_idx] = SlotState::Occupied(owner);
                let claimed_server_id = entry.server_id.clone();
                let claimed_gen = entry.load_generation;
                if !is_subagent {
                    if let Some(sid) = session_id {
                        for (other_srv_id, other_entry) in state.servers.iter_mut() {
                            if other_srv_id != &claimed_server_id || other_entry.load_generation != claimed_gen {
                                for slot in &mut other_entry.slots {
                                    if let Some(owner) = slot.owner() {
                                        if owner.session_id() == sid && !owner.is_subagent() {
                                            *slot = SlotState::Free;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
                return Ok(Some(ServerCapacityClaim {
                    server_id: claimed_server_id,
                    slot_idx: free_idx as u32,
                    request_id: request_id.to_string(),
                    session_id: session_id.map(str::to_string),
                    is_subagent,
                }));
            }
        }
        Ok(None)
    }

    /// Claim a slot on a SPECIFIC server runtime by server_id.
    #[cfg(test)]
    pub fn claim_server_slot(
        &self,
        server_id: &str,
        request_id: &str,
        session_id: Option<&str>,
        required_context: u32,
        is_subagent: bool,
    ) -> Result<Option<ServerCapacityClaim>, LocalCapacityError> {
        let mut state = self.inner.lock().unwrap();
        if state.loading_models.values().any(|id| id == server_id) {
            return Ok(None);
        }
        let Some(entry) = state.servers.get_mut(server_id) else {
            return Ok(None);
        };
        if !entry.healthy {
            return Ok(None);
        }

        // 1. Reuse already-owned slot:
        if let Some(owned_idx) = entry.find_owned_slot(is_subagent, session_id) {
            if let Some(owner) = entry.slots[owned_idx].owner_mut() {
                if owner.active_request_id().is_some() {
                    return Ok(None);
                }
                match owner {
                    SlotOwner::Caveman { active_request_id, required_context: req_ctx, .. } => {
                        *active_request_id = Some(request_id.to_string());
                        *req_ctx = required_context;
                    }
                    SlotOwner::Subagent { active_request_id, required_context: req_ctx, .. } => {
                        *active_request_id = Some(request_id.to_string());
                        *req_ctx = required_context;
                    }
                }
            }
            let claimed_server_id = entry.server_id.clone();
            let claimed_gen = entry.load_generation;
            if !is_subagent {
                if let Some(sid) = session_id {
                    for (other_srv_id, other_entry) in state.servers.iter_mut() {
                        if other_srv_id != &claimed_server_id || other_entry.load_generation != claimed_gen {
                            for slot in &mut other_entry.slots {
                                if let Some(owner) = slot.owner() {
                                    if owner.session_id() == sid && !owner.is_subagent() {
                                        *slot = SlotState::Free;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            return Ok(Some(ServerCapacityClaim {
                server_id: claimed_server_id,
                slot_idx: owned_idx as u32,
                request_id: request_id.to_string(),
                session_id: session_id.map(str::to_string),
                is_subagent,
            }));
        }

        // 2. Claim first free indexed slot:
        if let Some(free_idx) = entry.find_first_free_slot() {
            let owner = if is_subagent {
                SlotOwner::Subagent {
                    run_session_id: session_id.unwrap_or_default().to_string(),
                    parent_session_id: String::new(),
                    active_request_id: Some(request_id.to_string()),
                    required_context,
                }
            } else {
                SlotOwner::Caveman {
                    session_id: session_id.unwrap_or_default().to_string(),
                    active_request_id: Some(request_id.to_string()),
                    required_context,
                }
            };
            entry.slots[free_idx] = SlotState::Occupied(owner);
            let claimed_server_id = entry.server_id.clone();
            let claimed_gen = entry.load_generation;
            if !is_subagent {
                if let Some(sid) = session_id {
                    for (other_srv_id, other_entry) in state.servers.iter_mut() {
                        if other_srv_id != &claimed_server_id || other_entry.load_generation != claimed_gen {
                            for slot in &mut other_entry.slots {
                                if let Some(owner) = slot.owner() {
                                    if owner.session_id() == sid && !owner.is_subagent() {
                                        *slot = SlotState::Free;
                                    }
                                }
                            }
                        }
                    }
                }
            }
            return Ok(Some(ServerCapacityClaim {
                server_id: claimed_server_id,
                slot_idx: free_idx as u32,
                request_id: request_id.to_string(),
                session_id: session_id.map(str::to_string),
                is_subagent,
            }));
        }

        Ok(None)
    }

    pub fn reserve_new_server(
        &self,
        config: LocalServerConfig,
        required_context: u32,
    ) -> Result<NewServerReservation, LocalCapacityError> {
        self.reserve_server(config, required_context, false, None)
    }

    /// Adaptive launches use the same reservation/duplicate-load lifecycle,
    /// but real per-device calibration and allocation under LAUNCH_GATE decide
    /// memory fit. A weight-file estimate cannot predict RAM offload or context.
    pub fn reserve_adaptive_server(
        &self, config: LocalServerConfig, required_context: u32,
    ) -> Result<NewServerReservation, LocalCapacityError> {
        self.reserve_server(config, required_context, true, None)
    }

    pub fn reserve_primary(&self, config: LocalServerConfig) -> Result<NewServerReservation, LocalCapacityError> {
        let context = config.context_max;
        self.reserve_server(config, context, true, Some("primary"))
    }

    /// Reserve the exact resident generation before a reload can unload it.
    /// Prevent new claims and competing loads until the replacement commits
    /// or the owner releases the reservation.
    pub fn reserve_reload(
        &self, server_id: &str, model_id: &str, generation: u64,
    ) -> Option<NewServerReservation> {
        let mut state = self.inner.lock().unwrap();
        if state.loading_models.contains_key(model_id)
            || state.loading_models.values().any(|id| id == server_id) {
            return None;
        }
        let entry = state.servers.get(server_id)?;
        if !entry.healthy || entry.config.model_id != model_id || entry.load_generation != generation {
            return None;
        }
        let config = entry.config.clone();
        state.loading_models.insert(model_id.to_owned(), server_id.to_owned());
        Some(NewServerReservation { server_id: server_id.to_owned(), config, reserved_vram_mib: 0 })
    }

    fn reserve_server(
        &self, config: LocalServerConfig, required_context: u32, measured_admission: bool, server_id: Option<&str>,
    ) -> Result<NewServerReservation, LocalCapacityError> {
        let mut state = self.inner.lock().unwrap();
        if state.loading_models.contains_key(&config.model_id)
            || state.servers.values().any(|entry| entry.healthy && entry.config.model_id == config.model_id)
            || server_id.is_some_and(|id| state.loading_models.values().any(|reserved| reserved == id)) {
            return Err(LocalCapacityError {
                model_id: config.model_id.clone(),
                required_context,
                required_vram_mib: config.estimated_vram_mib,
                active_claims: 0,
                available_vram_mib: state.available_vram_mib,
            });
        }
        let available = state
            .available_vram_mib
            .map(|value| value.saturating_sub(state.reserved_vram_mib));
        if !measured_admission && available.is_none_or(|value| value < config.estimated_vram_mib) {
            return Err(LocalCapacityError {
                model_id: config.model_id.clone(),
                required_context,
                required_vram_mib: config.estimated_vram_mib,
                active_claims: state
                    .servers
                    .values()
                    .filter(|entry| entry.config.model_id == config.model_id)
                    .map(|entry| entry.owned_slots())
                    .sum(),
                available_vram_mib: available,
            });
        }
        let reserved_vram_mib = if measured_admission { 0 } else { config.estimated_vram_mib };
        state.reserved_vram_mib = state.reserved_vram_mib.saturating_add(reserved_vram_mib);
        let server_id = server_id.map(str::to_owned).unwrap_or_else(|| {
            state.next_server_id += 1;
            format!("local-{}", state.next_server_id)
        });
        state.loading_models.insert(config.model_id.clone(), server_id.clone());
        Ok(NewServerReservation {
            server_id,
            config,
            reserved_vram_mib,
        })
    }

    pub fn commit_new_server(&self, reservation: NewServerReservation, entry: LocalServerEntry) {
        let mut state = self.inner.lock().unwrap();
        state.reserved_vram_mib = state
            .reserved_vram_mib
            .saturating_sub(reservation.reserved_vram_mib);
        state.loading_models.remove(&reservation.config.model_id);
        state.servers.insert(entry.server_id.clone(), entry);
        self.capacity_freed.notify_waiters();
    }

    pub fn cancel_new_server(&self, reservation: &NewServerReservation) {
        let mut state = self.inner.lock().unwrap();
        state.reserved_vram_mib = state
            .reserved_vram_mib
            .saturating_sub(reservation.reserved_vram_mib);
        state.loading_models.remove(&reservation.config.model_id);
        self.capacity_freed.notify_waiters();
    }

    pub fn model_load_in_progress(&self, model_id: &str) -> bool {
        self.inner.lock().unwrap().loading_models.contains_key(model_id)
    }

    pub fn server_load_in_progress(&self, server_id: &str) -> bool {
        self.inner.lock().unwrap().loading_models.values().any(|id| id == server_id)
    }

    /// End of active inference pass for a lease.
    /// Clears `active_request_id` on the slot, but preserves persistent slot ownership
    /// for both Caveman (across turns) and Subagents (across ReadyForReview and corrections).
    pub fn release_claim(
        &self,
        server_id: &str,
        request_id: &str,
        session_id: Option<&str>,
    ) -> bool {
        let mut state = self.inner.lock().unwrap();
        let Some(entry) = state.servers.get_mut(server_id) else {
            return false;
        };
        let mut found = false;
        let mut freed = false;
        for slot in &mut entry.slots {
            if let Some(owner) = slot.owner_mut() {
                if owner.active_request_id() == Some(request_id) {
                    if let Some(sid) = session_id {
                        if owner.session_id() != sid {
                            continue;
                        }
                    }
                    match owner {
                        SlotOwner::Caveman { session_id, active_request_id, .. } => {
                            if session_id.trim().is_empty() {
                                *slot = SlotState::Free;
                                freed = true;
                            } else {
                                *active_request_id = None;
                            }
                        }
                        SlotOwner::Subagent { run_session_id, active_request_id, .. } => {
                            if run_session_id.trim().is_empty() {
                                *slot = SlotState::Free;
                                freed = true;
                            } else {
                                *active_request_id = None;
                            }
                        }
                    }
                    found = true;
                    break;
                }
            }
        }
        if found && !entry.has_active_inference() && state.retire_when_idle.remove(server_id) {
            state.servers.remove(server_id);
        }
        if found || freed {
            // Persistent session ownership is retained, but a completed
            // foreground turn makes that same slot available to its queued
            // auxiliary requests. Notify on active -> idle too.
            self.capacity_freed.notify_waiters();
        }
        found
    }

    /// Explicitly release a Subagent's indexed slot upon terminal resolution
    /// (`accept_agent`, `stop_agent`, `takeover_agent`).
    pub fn release_subagent_slot(&self, run_session_id: &str) -> bool {
        let mut state = self.inner.lock().unwrap();
        let mut any_removed = false;
        for entry in state.servers.values_mut() {
            for slot in &mut entry.slots {
                if let Some(owner) = slot.owner() {
                    if owner.is_subagent() && owner.session_id() == run_session_id {
                        *slot = SlotState::Free;
                        any_removed = true;
                    }
                }
            }
        }
        if any_removed {
            self.capacity_freed.notify_waiters();
        }
        any_removed
    }

    /// Explicitly release persistent slot residency for a Caveman session
    /// (e.g. when a session is deleted, unbound, or switched to a remote route).
    pub fn release_session_slot(&self, session_id: &str) -> bool {
        if session_id.trim().is_empty() {
            return false;
        }
        let mut state = self.inner.lock().unwrap();
        let mut any_removed = false;
        let mut to_retire = Vec::new();
        for (server_id, entry) in state.servers.iter_mut() {
            for slot in &mut entry.slots {
                if let Some(owner) = slot.owner() {
                    if owner.session_id() == session_id {
                        *slot = SlotState::Free;
                        any_removed = true;
                    }
                }
            }
            if !entry.has_active_inference() && entry.owned_slots() == 0 {
                to_retire.push(server_id.clone());
            }
        }
        for server_id in to_retire {
            if state.retire_when_idle.remove(&server_id) {
                state.servers.remove(&server_id);
            }
        }
        if any_removed {
            self.capacity_freed.notify_waiters();
        }
        any_removed
    }


    /// Explicitly release persistent slot residency for a Caveman session across all servers
    /// EXCEPT the designated (server_id, load_generation) runtime instance.
    pub fn release_session_slots_except_runtime(
        &self,
        session_id: &str,
        keep_runtime: Option<(&str, u64)>,
    ) -> bool {
        if session_id.trim().is_empty() {
            return false;
        }
        let mut state = self.inner.lock().unwrap();
        let mut any_removed = false;
        let mut to_retire = Vec::new();
        for (server_id, entry) in state.servers.iter_mut() {
            if let Some((keep_srv, keep_gen)) = keep_runtime {
                if server_id == keep_srv && entry.load_generation == keep_gen {
                    continue;
                }
            }
            for slot in &mut entry.slots {
                if let Some(owner) = slot.owner() {
                    if owner.session_id() == session_id && !owner.is_subagent() {
                        *slot = SlotState::Free;
                        any_removed = true;
                    }
                }
            }
            if !entry.has_active_inference() && entry.owned_slots() == 0 {
                to_retire.push(server_id.clone());
            }
        }
        for server_id in to_retire {
            if state.retire_when_idle.remove(&server_id) {
                state.servers.remove(&server_id);
            }
        }
        if any_removed {
            self.capacity_freed.notify_waiters();
        }
        any_removed
    }

    /// Clear all slot assignments for a server instance (e.g. when server is unloaded or reloaded).
    pub fn clear_server_slots(&self, server_id: &str) {
        let mut state = self.inner.lock().unwrap();
        if let Some(entry) = state.servers.get_mut(server_id) {
            for slot in &mut entry.slots {
                *slot = SlotState::Free;
            }
        }
        self.capacity_freed.notify_waiters();
    }


    /// Whether there is any healthy server in the pool configured for `model_id`.
    pub fn has_active_compatible_server(&self, model_id: &str) -> bool {
        let state = self.inner.lock().unwrap();
        state.servers.values().any(|entry| {
            entry.config.model_id == model_id && entry.healthy
        })
    }

    #[allow(dead_code)]
    pub fn active_claims(&self, server_id: &str) -> usize {
        self.inner
            .lock()
            .unwrap()
            .servers
            .get(server_id)
            .map(|entry| entry.owned_slots())
            .unwrap_or(0)
    }

    #[allow(dead_code)]
    pub fn server(&self, server_id: &str) -> Option<LocalServerEntry> {
        self.inner.lock().unwrap().servers.get(server_id).cloned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(model_id: &str, parallel_slots: u32, estimated_vram_mib: u64) -> LocalServerConfig {
        LocalServerConfig {
            model_id: model_id.to_string(),
            context_max: 16_384,
            parallel_slots,
            estimated_vram_mib,
            kv_unified: true,
        }
    }

    #[test]
    fn resident_activity_distinguishes_idle_owners_from_active_requests() {
        let pool=LocalServerPool::default();
        pool.upsert_server(LocalServerEntry::new_with_generation(
            "primary", "http://127.0.0.1:1", config("resident", 2, 4_000), 7));
        pool.upsert_server(LocalServerEntry::new_with_generation(
            "local-2", "http://127.0.0.1:2", config("other", 1, 4_000), 9));
        assert!(pool.claim_server_slot("primary","first",Some("owner"),8192,false).unwrap().is_some());
        assert!(pool.claim_server_slot("primary","second",Some("other-owner"),8192,false).unwrap().is_some());
        assert_eq!(pool.resident_activity(),vec![("local-2".into(),9,0),("primary".into(),7,2)]);
        assert!(pool.release_claim("primary","first",Some("owner")));
        assert_eq!(pool.active_claims_for("primary").len(),2);
        assert_eq!(pool.resident_activity(),vec![("local-2".into(),9,0),("primary".into(),7,1)]);
        pool.mark_unhealthy("local-2");
        assert_eq!(pool.resident_activity(),vec![("primary".into(),7,1)]);
    }

    #[test]
    fn reload_reservation_owns_only_the_exact_server_and_generation() {
        let pool = LocalServerPool::default();
        pool.set_available_vram(Some(12_000));
        pool.upsert_server(LocalServerEntry::new_with_generation(
            "primary", "http://127.0.0.1:1", config("resident", 1, 4_000), 1));
        pool.upsert_server(LocalServerEntry::new_with_generation(
            "local-2", "http://127.0.0.1:2", config("reload", 1, 4_000), 9));
        assert!(pool.reserve_reload("primary", "reload", 1).is_none());
        assert!(pool.reserve_reload("local-2", "reload", 8).is_none());
        let reload = pool.reserve_reload("local-2", "reload", 9).unwrap();
        assert_eq!(reload.server_id, "local-2");
        assert!(pool.reserve_reload("local-2", "reload", 9).is_none());
        assert!(pool.reserve_adaptive_server(config("reload", 1, 4_000), 8192).is_err());
        assert!(pool.claim_compatible_server("reload", "blocked", Some("owner"), 8192, false).unwrap().is_none());
        assert!(pool.claim_server_slot("local-2", "blocked", Some("owner"), 8192, false).unwrap().is_none());
        assert!(pool.claim_compatible_server("resident", "live", Some("other"), 8192, false).unwrap().is_some());
        pool.cancel_new_server(&reload);
        assert!(pool.claim_compatible_server("reload", "resumed", Some("owner"), 8192, false).unwrap().is_some());
        assert!(pool.server("primary").unwrap().healthy);
        assert_eq!(pool.available_vram_mib(), Some(12_000));
    }

    #[test]
    fn primary_reservation_cannot_be_reused_by_another_model() {
        let pool = LocalServerPool::default();
        let first = pool.reserve_primary(config("first", 1, 4_000)).unwrap();
        assert!(pool.reserve_primary(config("second", 1, 4_000)).is_err());
        let extra = pool.reserve_adaptive_server(config("second", 1, 4_000), 8192).unwrap();
        assert_ne!(first.server_id, extra.server_id);
        pool.cancel_new_server(&first);
        assert!(pool.server_load_in_progress(&extra.server_id));
        pool.cancel_new_server(&extra);
    }

    #[test]
    fn a_different_model_gets_its_own_server_when_vram_allows() {
        let pool = LocalServerPool::default();
        pool.set_available_vram(Some(12_000));
        pool.upsert_server(LocalServerEntry::new(
            "primary",
            "http://127.0.0.1:1",
            config("model-a", 4, 4_000),
        ));

        assert!(pool
            .claim_compatible_server("model-b", "request-b", Some("session-b"), 8_000, false)
            .unwrap()
            .is_none());

        let reservation = pool
            .reserve_new_server(config("model-b", 4, 5_000), 8_000)
            .expect("a second model fits in the remaining VRAM");
        assert_eq!(reservation.config.model_id, "model-b");

        let mut entry = LocalServerEntry::new(
            reservation.server_id.clone(),
            "http://127.0.0.1:2",
            reservation.config.clone(),
        );
        let claim = entry
            .claim_before_registration("request-b", Some("session-b"), 8_000, false)
            .expect("the new server is claimable");
        pool.commit_new_server(reservation.clone(), entry);
        assert_eq!(claim.server_id, reservation.server_id);
        assert_eq!(claim.slot_idx, 0);

        let a = pool
            .claim_compatible_server("model-a", "request-a", Some("session-a"), 8_000, false)
            .unwrap()
            .expect("model A still has its own slots");
        assert_eq!(a.server_id, "primary");
        assert_eq!(a.slot_idx, 0);
    }

    #[test]
    fn a_second_model_is_refused_only_when_the_vram_is_actually_gone() {
        let pool = LocalServerPool::default();
        pool.set_available_vram(Some(6_000));
        pool.upsert_server(LocalServerEntry::new(
            "primary",
            "http://127.0.0.1:1",
            config("model-a", 4, 4_000),
        ));

        let error = pool
            .reserve_new_server(config("model-b", 4, 9_000), 8_000)
            .expect_err("9,000 MiB does not fit in 6,000");
        assert_eq!(error.model_id, "model-b");
        assert_eq!(error.required_vram_mib, 9_000);
        assert_eq!(error.available_vram_mib, Some(6_000));
        assert!(error.to_string().contains("model=model-b"));
        assert!(error.to_string().contains(LOCAL_MODEL_CAPACITY_EXHAUSTED));
    }

    #[test]
    fn adaptive_reservation_defers_coarse_estimate_but_keeps_pool_ownership() {
        let pool = LocalServerPool::default();
        pool.set_available_vram(Some(6_000));
        pool.upsert_server(LocalServerEntry::new("primary", "http://127.0.0.1:1", config("model-a", 4, 4_000)));
        let standard = pool.reserve_new_server(config("standard", 1, 2_000), 8_000).unwrap();
        let adaptive = pool.reserve_adaptive_server(config("model-b", 4, 9_000), 8_000).unwrap();
        assert_eq!(pool.available_vram_mib(), Some(4_000));
        assert!(pool.reserve_adaptive_server(config("model-b", 4, 9_000), 8_000).is_err());
        assert!(pool.model_load_in_progress("model-b"));
        assert!(pool.claim_compatible_server("model-a", "existing", Some("owner"), 8_000, false).unwrap().is_some());
        pool.cancel_new_server(&adaptive);
        assert!(!pool.model_load_in_progress("model-b"));
        assert_eq!(pool.available_vram_mib(), Some(4_000));
        let adaptive = pool.reserve_adaptive_server(config("model-b", 4, 9_000), 8_000).unwrap();
        let mut actual = config("model-b", 4, 3_000);
        actual.context_max = 4_096;
        let mut entry = LocalServerEntry::new(adaptive.server_id.clone(), "http://127.0.0.1:2", actual);
        pool.upsert_server(entry.clone());
        assert!(!pool.has_active_compatible_server("model-b"));
        assert!(entry.claim_before_registration("too-large", Some("owner-b"), 8_000, false).is_none());
        assert!(entry.claim_before_registration("fits", Some("owner-b"), 4_000, false).is_some());
        pool.commit_new_server(adaptive, entry);
        assert_eq!(pool.available_vram_mib(), Some(4_000));
        assert!(pool.has_active_compatible_server("model-b"));
        pool.cancel_new_server(&standard);
        assert_eq!(pool.available_vram_mib(), Some(6_000));
    }

    #[test]
    fn same_model_claims_share_healthy_parallel_slots() {
        let pool = LocalServerPool::default();
        pool.upsert_server(LocalServerEntry::new(
            "primary",
            "http://127.0.0.1:1",
            config("model-a", 2, 4_000),
        ));

        let first = pool
            .claim_compatible_server("model-a", "request-a", Some("session-a"), 8_000, false)
            .unwrap()
            .unwrap();
        let second = pool
            .claim_compatible_server("model-a", "request-b", Some("session-b"), 8_000, false)
            .unwrap()
            .unwrap();
        assert_eq!(first.server_id, "primary");
        assert_eq!(first.slot_idx, 0);
        assert_eq!(second.server_id, "primary");
        assert_eq!(second.slot_idx, 1);
        assert_eq!(pool.active_claims("primary"), 2);
    }

    // =========================================================================
    // SPEC TESTS: INDEXED SLOTS & AGENT RUN REVIEW LIFECYCLE
    // =========================================================================

    /// TEST A1 — Caveman gets stable slot index across turns
    #[test]
    fn test_a1_caveman_gets_stable_slot_index() {
        let pool = LocalServerPool::default();
        pool.upsert_server(LocalServerEntry::new(
            "primary",
            "http://127.0.0.1:1",
            config("qwen-27b", 2, 18_000),
        ));

        // Turn 1: Caveman A claims slot 0
        let claim_1 = pool
            .claim_compatible_server("qwen-27b", "req-1", Some("session-a"), 8_000, false)
            .unwrap()
            .unwrap();
        assert_eq!(claim_1.slot_idx, 0, "Caveman A assigned slot 0");

        // Turn 1 ends (lease drop calls release_claim)
        let _ = pool.release_claim("primary", "req-1", Some("session-a"));
        assert_eq!(pool.active_claims("primary"), 1, "Slot 0 remains owned by Caveman A");

        // Turn 2: Caveman A reclaims -> reuses slot 0
        let claim_2 = pool
            .claim_compatible_server("qwen-27b", "req-2", Some("session-a"), 8_000, false)
            .unwrap()
            .unwrap();
        assert_eq!(claim_2.slot_idx, 0, "Caveman A reuses slot 0");
        assert_eq!(pool.active_claims("primary"), 1, "No extra slot consumed");
    }

    #[test]
    fn single_slot_title_borrows_its_own_session_after_foreground_turn() {
        let pool = LocalServerPool::default();
        pool.upsert_server(LocalServerEntry::new(
            "primary", "http://127.0.0.1:8080", config("minicpm", 1, 18_000),
        ));
        let main = pool.claim_compatible_server(
            "minicpm", "chat-1", Some("caveman-149"), 64_000, false,
        ).unwrap().unwrap();
        assert_eq!(main.slot_idx, 0);
        // The first title attempt must not overwrite an active chat lease.
        assert!(pool.claim_compatible_server(
            "minicpm", "session-title-1", Some("caveman-149"), 2_000, false,
        ).unwrap().is_none());
        assert_eq!(
            pool.active_claims_for("primary")[0].request_id, "chat-1",
            "A failed title claim must leave the chat release authority intact"
        );
        assert!(pool.release_claim("primary", "chat-1", Some("caveman-149")));
        let title = pool.claim_compatible_server(
            "minicpm", "session-title-1", Some("caveman-149"), 2_000, false,
        ).unwrap().unwrap();
        assert_eq!(title.server_id, "primary");
        assert_eq!(title.slot_idx, 0);
        assert_eq!(pool.active_claims("primary"), 1);
        assert!(pool.release_claim("primary", "session-title-1", Some("caveman-149")));
        let next_chat = pool.claim_compatible_server(
            "minicpm", "chat-2", Some("caveman-149"), 64_000, false,
        ).unwrap().unwrap();
        assert_eq!(next_chat.slot_idx, 0);
    }

    #[tokio::test]
    async fn releasing_a_busy_persistent_slot_wakes_waiting_title() {
        let pool = LocalServerPool::default();
        pool.upsert_server(LocalServerEntry::new(
            "primary", "http://127.0.0.1:8080", config("minicpm", 1, 18_000),
        ));
        pool.claim_compatible_server("minicpm", "chat-1", Some("caveman-149"), 64_000, false)
            .unwrap().unwrap();
        let notified = pool.capacity_freed.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        assert!(pool.claim_compatible_server(
            "minicpm", "title-1", Some("caveman-149"), 2_000, false,
        ).unwrap().is_none());
        assert!(pool.release_claim("primary", "chat-1", Some("caveman-149")));
        tokio::time::timeout(std::time::Duration::from_millis(100), notified)
            .await.expect("persistent slot becoming idle must notify waiters");
    }

    #[tokio::test]
    async fn invalidating_a_dead_resident_wakes_slot_waiters() {
        let pool = LocalServerPool::default();
        pool.upsert_server(LocalServerEntry::new(
            "primary", "http://127.0.0.1:8080", config("minicpm", 1, 18_000),
        ));
        let notified = pool.capacity_freed.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        pool.mark_unhealthy("primary");
        tokio::time::timeout(std::time::Duration::from_millis(100), notified)
            .await.expect("a dead server must wake pending admission");
        assert!(!pool.has_active_compatible_server("minicpm"));
    }

    /// TEST A2 — Different Cavemen get distinct slot indexes
    #[test]
    fn test_a2_different_cavemen_get_different_indexes() {
        let pool = LocalServerPool::default();
        pool.upsert_server(LocalServerEntry::new(
            "primary",
            "http://127.0.0.1:1",
            config("qwen-27b", 4, 18_000),
        ));

        let claim_a = pool.claim_compatible_server("qwen-27b", "req-a", Some("session-a"), 8_000, false).unwrap().unwrap();
        let claim_b = pool.claim_compatible_server("qwen-27b", "req-b", Some("session-b"), 8_000, false).unwrap().unwrap();
        let claim_c = pool.claim_compatible_server("qwen-27b", "req-c", Some("session-c"), 8_000, false).unwrap().unwrap();

        assert_eq!(claim_a.slot_idx, 0);
        assert_eq!(claim_b.slot_idx, 1);
        assert_eq!(claim_c.slot_idx, 2);
        assert_eq!(pool.active_claims("primary"), 3);
    }

    /// TEST A3 — Capacity uses owned slots (Subagent in ReadyForReview blocks new claims)
    #[test]
    fn test_a3_capacity_uses_owned_slots() {
        let pool = LocalServerPool::default();
        pool.upsert_server(LocalServerEntry::new(
            "primary",
            "http://127.0.0.1:1",
            config("qwen-27b", 2, 18_000),
        ));

        // Caveman A owns slot 0
        let c_a = pool.claim_compatible_server("qwen-27b", "req-a", Some("session-a"), 8_000, false).unwrap().unwrap();
        assert_eq!(c_a.slot_idx, 0);

        // Subagent A owns slot 1
        let s_a = pool.claim_compatible_server("qwen-27b", "req-sub-a", Some("run-sub-a"), 8_000, true).unwrap().unwrap();
        assert_eq!(s_a.slot_idx, 1);

        // Subagent A finishes turn -> enters ReadyForReview (lease drops)
        pool.release_claim("primary", "req-sub-a", Some("run-sub-a"));

        // Slot 1 is STILL owned by Subagent A during ReadyForReview
        assert_eq!(pool.active_claims("primary"), 2);

        // New Caveman B waits
        assert!(pool.claim_compatible_server("qwen-27b", "req-b", Some("session-b"), 8_000, false).unwrap().is_none());
        // New Subagent B waits
        assert!(pool.claim_compatible_server("qwen-27b", "req-sub-b", Some("run-sub-b"), 8_000, true).unwrap().is_none());
    }

    /// TEST C1, C2, C3, C4, C5 — Subagent lifetime & terminal release
    #[test]
    fn test_subagent_lifetime_and_terminal_release() {
        let pool = LocalServerPool::default();
        pool.upsert_server(LocalServerEntry::new(
            "primary",
            "http://127.0.0.1:1",
            config("qwen-27b", 2, 18_000),
        ));

        // Caveman A on slot 0
        pool.claim_compatible_server("qwen-27b", "req-a", Some("session-a"), 8_000, false).unwrap().unwrap();

        // Subagent A on slot 1
        let s_claim = pool.claim_compatible_server("qwen-27b", "req-sub-a", Some("run-1"), 8_000, true).unwrap().unwrap();
        assert_eq!(s_claim.slot_idx, 1);

        // TEST C1: Inference finishes -> ReadyForReview -> lease drops -> slot 1 remains owned
        pool.release_claim("primary", "req-sub-a", Some("run-1"));
        assert_eq!(pool.active_claims("primary"), 2, "Slot 1 still owned during ReadyForReview");

        // TEST C5: message_agent(correction=true) -> same run reuses slot 1
        let c_claim = pool.claim_compatible_server("qwen-27b", "req-corr-1", Some("run-1"), 8_000, true).unwrap().unwrap();
        assert_eq!(c_claim.slot_idx, 1, "Correction reuses slot 1");
        pool.release_claim("primary", "req-corr-1", Some("run-1"));
        assert_eq!(pool.active_claims("primary"), 2);

        // TEST C2: accept_agent -> releases subagent slot
        assert!(pool.release_subagent_slot("run-1"));
        assert_eq!(pool.active_claims("primary"), 1, "Slot 1 is freed on accept");

        // Now new Subagent B can acquire slot 1
        let s_b = pool.claim_compatible_server("qwen-27b", "req-sub-b", Some("run-2"), 8_000, true).unwrap().unwrap();
        assert_eq!(s_b.slot_idx, 1);

        // TEST C3: stop_agent -> releases subagent slot
        assert!(pool.release_subagent_slot("run-2"));
        assert_eq!(pool.active_claims("primary"), 1);

        // TEST C4: takeover_agent -> releases subagent slot
        let s_c = pool.claim_compatible_server("qwen-27b", "req-sub-c", Some("run-3"), 8_000, true).unwrap().unwrap();
        assert_eq!(s_c.slot_idx, 1);
        assert!(pool.release_subagent_slot("run-3"));
        assert_eq!(pool.active_claims("primary"), 1);
    }

    /// TEST F1, F2, F3 — Active inference vs owned slots
    #[test]
    fn test_active_inference_vs_owned_slots() {
        let pool = LocalServerPool::default();
        pool.upsert_server(LocalServerEntry::new(
            "primary",
            "http://127.0.0.1:1",
            config("qwen-27b", 2, 18_000),
        ));

        // Caveman A claims slot 0
        pool.claim_compatible_server("qwen-27b", "req-a", Some("session-a"), 8_000, false).unwrap().unwrap();
        let entry = pool.server("primary").unwrap();
        assert_eq!(entry.owned_slots(), 1);
        assert_eq!(entry.active_inference_count(), 1, "TEST F3: Working Caveman active inference yes");

        // Caveman A becomes idle (lease drops)
        pool.release_claim("primary", "req-a", Some("session-a"));
        let entry = pool.server("primary").unwrap();
        assert_eq!(entry.owned_slots(), 1, "TEST F1: Idle Caveman owned slot yes");
        assert_eq!(entry.active_inference_count(), 0, "TEST F1: Idle Caveman active inference no");

        // Subagent A claims slot 1 (Working)
        pool.claim_compatible_server("qwen-27b", "req-sub", Some("run-1"), 8_000, true).unwrap().unwrap();
        let entry = pool.server("primary").unwrap();
        assert_eq!(entry.owned_slots(), 2);
        assert_eq!(entry.active_inference_count(), 1, "TEST F3: Working subagent active inference yes");

        // Subagent A completes turn -> ReadyForReview (lease drops)
        pool.release_claim("primary", "req-sub", Some("run-1"));
        let entry = pool.server("primary").unwrap();
        assert_eq!(entry.owned_slots(), 2, "TEST F2: ReadyForReview subagent owned slot yes");
        assert_eq!(entry.active_inference_count(), 0, "TEST F2: ReadyForReview subagent active inference no");
    }

    /// TEST H1..H5 — Session lifecycle release
    #[test]
    fn test_session_lifecycle_release() {
        let pool = LocalServerPool::default();
        pool.upsert_server(LocalServerEntry::new(
            "primary",
            "http://127.0.0.1:1",
            config("qwen-27b", 2, 18_000),
        ));

        // Caveman A owns slot 0
        pool.claim_compatible_server("qwen-27b", "req-a", Some("session-a"), 8_000, false).unwrap().unwrap();
        pool.release_claim("primary", "req-a", Some("session-a"));

        // TEST H2: Tab switch / visible switch -> slot NOT released
        assert_eq!(pool.active_claims("primary"), 1);

        // TEST H1 / H3 / H4 / H5: explicit session release (deletion/unbind/route change)
        assert!(pool.release_session_slot("session-a"));
        assert_eq!(pool.active_claims("primary"), 0, "Slot released on explicit session release");
    }

    #[test]
    fn stale_scheduled_release_cannot_clear_another_request_on_the_same_session_slot() {
        let pool = LocalServerPool::default();
        pool.upsert_server(LocalServerEntry::new_with_generation(
            "primary",
            "http://127.0.0.1:8080",
            config("qwen-27b", 1, 18_000),
            1,
        ));
        let claim = pool
            .claim_compatible_server("qwen-27b", "request-live", Some("session-a"), 8_000, false)
            .unwrap()
            .unwrap();

        assert!(!pool.release_claim(&claim.server_id, "request-stale", Some("session-a")));
        let claims = pool.active_claims_for(&claim.server_id);
        assert_eq!(claims.len(), 1);
        assert_eq!(claims[0].request_id, "request-live");
    }

    /// TEST 2A — Different models, different runtimes
    #[test]
    fn test_2a_different_models_different_runtimes() {
        let pool = LocalServerPool::default();
        pool.upsert_server(LocalServerEntry::new_with_generation(
            "server-a",
            "http://127.0.0.1:8081",
            config("model-a", 2, 18_000),
            1,
        ));
        pool.upsert_server(LocalServerEntry::new_with_generation(
            "server-b",
            "http://127.0.0.1:8082",
            config("model-b", 2, 18_000),
            1,
        ));

        // Session S owns slot on Server A
        let claim_a = pool.claim_compatible_server("model-a", "req-1", Some("session-s"), 8_000, false).unwrap().unwrap();
        assert_eq!(claim_a.server_id, "server-a");
        pool.release_claim("server-a", "req-1", Some("session-s"));
        assert_eq!(pool.active_claims("server-a"), 1);

        // Bind Session S to Runtime B (server-b, gen 1)
        let released = pool.release_session_slots_except_runtime("session-s", Some(("server-b", 1)));
        assert!(released, "Old slot on Server A must be released at binding transition");
        assert_eq!(pool.active_claims("server-a"), 0, "Server A slot freed immediately before B inference");

        // First inference on B succeeds
        let claim_b = pool.claim_compatible_server("model-b", "req-2", Some("session-s"), 8_000, false).unwrap().unwrap();
        assert_eq!(claim_b.server_id, "server-b");
        assert_eq!(pool.active_claims("server-b"), 1);
    }

    /// TEST 2B — SAME model_id, different server runtime
    #[test]
    fn test_2b_same_model_different_server_runtime() {
        let pool = LocalServerPool::default();
        // Server A and Server B both run "model-x"
        pool.upsert_server(LocalServerEntry::new_with_generation(
            "server-a",
            "http://127.0.0.1:8081",
            config("model-x", 2, 18_000),
            1,
        ));
        pool.upsert_server(LocalServerEntry::new_with_generation(
            "server-b",
            "http://127.0.0.1:8082",
            config("model-x", 2, 18_000),
            1,
        ));

        // Session S and Session U both own slots on Server A
        let _ = pool.claim_compatible_server("model-x", "req-s", Some("session-s"), 8_000, false).unwrap().unwrap();
        pool.release_claim("server-a", "req-s", Some("session-s"));
        let _ = pool.claim_compatible_server("model-x", "req-u", Some("session-u"), 8_000, false).unwrap().unwrap();
        pool.release_claim("server-a", "req-u", Some("session-u"));

        assert_eq!(pool.active_claims("server-a"), 2);
        assert_eq!(pool.active_claims("server-b"), 0);

        // Bind Session S to Runtime B (server-b, gen 1) — model_id is identical ("model-x")
        let released = pool.release_session_slots_except_runtime("session-s", Some(("server-b", 1)));
        assert!(released, "Old slot on Server A must be released based on runtime identity");

        // Assert Server A slot for S is Free, but Session U remains on Server A
        assert_eq!(pool.active_claims("server-a"), 1);
        let a_claims = pool.active_claims_for("server-a");
        assert_eq!(a_claims[0].session_id.as_deref(), Some("session-u"));

        // Now claim on Server B
        let claim_b = pool.claim_server_slot("server-b", "req-s2", Some("session-s"), 8_000, false).unwrap().unwrap();
        assert_eq!(claim_b.server_id, "server-b");
        assert_eq!(pool.active_claims("server-b"), 1);
    }

    /// TEST 2C — Same server_id, new load generation
    #[test]
    fn test_2c_same_server_new_load_generation() {
        let pool = LocalServerPool::default();
        pool.upsert_server(LocalServerEntry::new_with_generation(
            "primary",
            "http://127.0.0.1:8080",
            config("model-shared", 2, 18_000),
            1,
        ));

        // Generation 1 acquires slot for Session S
        let c1 = pool.claim_compatible_server("model-shared", "req-1", Some("session-s"), 8_000, false).unwrap().unwrap();
        assert_eq!(c1.slot_idx, 0);
        assert_eq!(pool.active_claims("primary"), 1);

        // Server reloads into Generation 2 on same server_id "primary"
        pool.upsert_server(LocalServerEntry::new_with_generation(
            "primary",
            "http://127.0.0.1:8080",
            config("model-shared", 2, 18_000),
            2,
        ));

        // Generation 2 starts clean; Gen 1 ownership is not recognized as Gen 2
        assert_eq!(pool.active_claims("primary"), 0, "New generation on same server_id starts with clean free slots");

        // Session S acquires slot on Generation 2
        let c2 = pool.claim_compatible_server("model-shared", "req-2", Some("session-s"), 8_000, false).unwrap().unwrap();
        assert_eq!(c2.slot_idx, 0);
        assert_eq!(pool.active_claims("primary"), 1);
    }

    /// TEST 2D — Same runtime, no unnecessary release
    #[test]
    fn test_2d_same_runtime_no_unnecessary_release() {
        let pool = LocalServerPool::default();
        pool.upsert_server(LocalServerEntry::new_with_generation(
            "server-a",
            "http://127.0.0.1:8081",
            config("model-a", 2, 18_000),
            1,
        ));

        // Session S acquires slot on (server-a, gen 1)
        let _ = pool.claim_compatible_server("model-a", "req-1", Some("session-s"), 8_000, false).unwrap().unwrap();
        pool.release_claim("server-a", "req-1", Some("session-s"));
        assert_eq!(pool.active_claims("server-a"), 1);

        // Binding refreshed for the SAME runtime (server-a, gen 1)
        let released = pool.release_session_slots_except_runtime("session-s", Some(("server-a", 1)));
        assert!(!released, "No release should occur when binding to the same runtime instance");
        assert_eq!(pool.active_claims("server-a"), 1, "Slot remains owned without churn");
    }

    /// TEST 8 — Generation-safe reload
    #[test]
    fn test_generation_safe_reload() {
        let pool = LocalServerPool::default();
        pool.upsert_server(LocalServerEntry::new(
            "primary",
            "http://127.0.0.1:8080",
            config("model-gen1", 2, 18_000),
        ));

        // Generation 1 acquires slot
        let c1 = pool.claim_compatible_server("model-gen1", "req-1", Some("session-1"), 8_000, false).unwrap().unwrap();
        assert_eq!(c1.slot_idx, 0);
        assert_eq!(pool.active_claims("primary"), 1);

        // Server unloads (Generation 1 teardown)
        pool.clear_server_slots("primary");
        assert_eq!(pool.active_claims("primary"), 0, "Generation 1 ownership cleared");

        // Generation 2 registers on same server_id
        pool.upsert_server(LocalServerEntry::new(
            "primary",
            "http://127.0.0.1:8080",
            config("model-gen2", 2, 18_000),
        ));

        // Generation 2 starts clean
        assert_eq!(pool.active_claims("primary"), 0);

        // Session 1 claims on Generation 2
        let c2 = pool.claim_compatible_server("model-gen2", "req-2", Some("session-1"), 8_000, false).unwrap().unwrap();
        assert_eq!(c2.slot_idx, 0);
        assert_eq!(pool.active_claims("primary"), 1);
    }

    #[test]
    fn test_ephemeral_background_task_releases_slot_immediately() {
        let pool = LocalServerPool::default();
        pool.upsert_server(LocalServerEntry::new(
            "primary",
            "http://127.0.0.1:8080",
            config("model-ephemeral", 2, 18_000),
        ));

        // 1. Caveman session-1 acquires Slot 0
        let c1 = pool.claim_compatible_server("model-ephemeral", "req-1", Some("session-1"), 8_000, false).unwrap().unwrap();
        assert_eq!(c1.slot_idx, 0);
        pool.release_claim("primary", "req-1", Some("session-1"));
        assert_eq!(pool.active_claims("primary"), 1, "Session-1 persistently owns Slot 0");

        // 2. Ephemeral session-title task (session_id: None) acquires Slot 1
        let title_claim = pool.claim_compatible_server("model-ephemeral", "title-req-1", None, 2_000, false).unwrap().unwrap();
        assert_eq!(title_claim.slot_idx, 1);
        assert_eq!(pool.active_claims("primary"), 2);

        // 3. Ephemeral task completes: release_claim MUST immediately free Slot 1
        pool.release_claim("primary", "title-req-1", None);
        assert_eq!(pool.active_claims("primary"), 1, "Slot 1 was immediately freed; only session-1 remains owned");

        // 4. Subagent can now claim Slot 1 without being blocked!
        let sub_claim = pool.claim_compatible_server("model-ephemeral", "sub-req-1", Some("subagent-run-1"), 8_000, true).unwrap().unwrap();
        assert_eq!(sub_claim.slot_idx, 1, "Subagent successfully acquired freed Slot 1");
    }

    #[test]
    fn pulse_cleanup_gate_is_ownerless_and_generation_exact() {
        let pool = LocalServerPool::default();
        pool.upsert_server(LocalServerEntry::new_with_generation(
            "local-1",
            "http://127.0.0.1:8081",
            config("model-pulse", 1, 8_000),
            41,
        ));
        let claim = pool
            .claim_compatible_server("model-pulse", "pulse-request", Some("pulse-session"), 8_000, false)
            .unwrap()
            .unwrap();
        assert!(!pool.mark_runtime_unhealthy_if_ownerless("local-1", 41));
        pool.release_claim(&claim.server_id, &claim.request_id, claim.session_id.as_deref());
        pool.release_session_slot("pulse-session");
        assert!(!pool.mark_runtime_unhealthy_if_ownerless("local-1", 40));
        assert!(pool.mark_runtime_unhealthy_if_ownerless("local-1", 41));
        assert!(!pool.server("local-1").unwrap().healthy);
    }

    #[test]
    fn concurrent_unloaded_model_starts_share_one_reservation_gate() {
        let pool = LocalServerPool::default();
        pool.set_available_vram(Some(32_000));
        let first = pool.reserve_new_server(config("same-model", 2, 8_000), 8_000).unwrap();
        assert!(pool.model_load_in_progress("same-model"));
        assert!(pool.reserve_new_server(config("same-model", 2, 8_000), 8_000).is_err());
        pool.cancel_new_server(&first);
        assert!(!pool.model_load_in_progress("same-model"));
        assert!(pool.reserve_new_server(config("same-model", 2, 8_000), 8_000).is_ok());
    }
}
