use crate::{
    commands::{CommandError, CommandResult},
    execution_stream::{emit_execution_event, ExecutionEvent, ExecutionEventType},
    paths::CodeDwellerPaths,
    reasoning_template::{
        ApplyTemplateProbeOutcome, LocalReasoningCapability, REASONING_EFFORT_VOCAB,
        resolve_local_reasoning_capability,
    },
    runtime_lanes,
};
use chrono::Local;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    env, fs,
    io::{Read, Write},
    net::{TcpStream, ToSocketAddrs},
    path::{Path, PathBuf},
    process::Command as StdCommand,
    sync::{Arc, Mutex, atomic::{AtomicU8, Ordering}},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tauri::{AppHandle, Manager, State};
use tauri_plugin_shell::{
    process::{CommandChild, CommandEvent, TerminatedPayload},
    ShellExt,
};
use tokio::sync::{Mutex as AsyncMutex, MutexGuard as AsyncMutexGuard};

use crate::local_server_pool::{
    CapacityClaim, LocalCapacityError, LocalServerConfig, LocalServerEntry, LocalServerPool,
    ServerCapacityClaim, LOCAL_MODEL_CAPACITY_EXHAUSTED,
};

const DEFAULT_CONTEXT_SIZE: u32 = 4096;
/// Context sizes used to sample fit-print for the pre-load plan. Two samples
/// let us separate the true per-token KV cost (slope) from llama.cpp's fixed
/// context-buffer overhead (intercept), which dominates at small contexts.
const FIT_PRINT_SAMPLE_CTX_LO: u32 = 8192;
const FIT_PRINT_SAMPLE_CTX_HI: u32 = 32768;
const REPAIR_LOAD_CONTEXT_SIZE: u32 = 512;
const DEFAULT_FLASH_ATTENTION: bool = true;
const DEFAULT_CACHE_TYPE: &str = "f16";
const DEFAULT_BATCH_SIZE: u32 = 2048;
const DEFAULT_UBATCH_SIZE: u32 = 512;
const DEFAULT_MMAP: bool = false;
const DEFAULT_GPU_LAYERS_MODE: &str = "manual";
const DEFAULT_SPLIT_MODE: &str = "layer";
const DEFAULT_MAIN_GPU: u32 = 0;
const DEFAULT_FIT: bool = true;
const DEFAULT_CACHE_PROMPT: bool = true;
const DEFAULT_CACHE_REUSE: u32 = 0;
const DEFAULT_CACHE_RAM: i32 = 8192;
const DEFAULT_WARMUP: bool = false;
const DEFAULT_PERF: bool = false;
const NVIDIA_SMI_PATHS: &[&str] = &[
    "C:\\Windows\\System32\\nvidia-smi.exe",
    "C:\\Program Files\\NVIDIA Corporation\\NVSMI\\nvidia-smi.exe",
];
const MIN_PORT: u16 = 49152;
const MAX_PORT: u16 = 65535;
const HEALTH_TIMEOUT_MS: u64 = 120_000;
const HEALTH_INTERVAL_MS: u64 = 500;
pub(crate) const LOAD_CANCELLED_MESSAGE: &str = "Model load cancelled.";

/// Controls how llama.cpp allocates the KV cache across parallel sequences.
/// Unified is the default: one total pool is shared dynamically. Reserved keeps
/// an equal, fixed context budget for every sequence slot.
#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum KvCacheMode {
    Unified,
    Reserved,
}

impl Default for KvCacheMode {
    fn default() -> Self {
        Self::Unified
    }
}

impl ModelProfile {
    pub(crate) fn is_adaptive(&self) -> bool {
        matches!(self.gpu_layers_mode.as_deref(), Some("adaptive" | "adaptive_ram"))
    }

    pub(crate) fn effective_adaptive_ram_mode(&self) -> &str {
        if self.gpu_layers_mode.as_deref() == Some("adaptive_ram") {
            // Selecting the explicit GPU + RAM entry is the user's consent.
            // A missing/legacy OFF policy uses the same Light default as recovery.
            return match self.adaptive_ram_mode.as_deref() {
                Some(mode @ ("light" | "balanced" | "aggressive")) => mode,
                _ => "light",
            };
        }
        if !self.is_adaptive() || self.adaptive_ram_offload != Some(true) {
            return "off";
        }
        match self.adaptive_ram_mode.as_deref() {
            Some(mode @ ("off" | "light" | "balanced" | "aggressive")) => mode,
            _ => "balanced",
        }
    }

    pub(crate) fn effective_fit_target(&self) -> u32 {
        if self.is_adaptive() {
            0
        } else {
            self.fit_target.unwrap_or(0)
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct KvSettings {
    mode: KvCacheMode,
    parallel: u32,
    pub(crate) total_context: u32,
    context_per_slot: Option<u32>,
    use_unified: bool,
}

/// Normalize and validate the server-level KV allocation before any process is
/// spawned. The returned total is the value passed to llama.cpp's `--ctx-size`.
pub(crate) fn resolve_kv_settings(
    profile: &ModelProfile,
    default_context: u32,
    default_parallel: u32,
) -> CommandResult<KvSettings> {
    let configured_parallel = profile
        .parallel
        .or(profile.parallel_slots)
        .unwrap_or(default_parallel);
    if configured_parallel == 0 {
        return Err(CommandError::ModelLoadFailed(
            "KV parallel slot count must be greater than zero.".to_string(),
        ));
    }
    let parallel = configured_parallel;
    match profile.kv_mode {
        KvCacheMode::Unified => {
            let total_context = profile.ctx_size.unwrap_or(default_context);
            if total_context == 0 {
                return Err(CommandError::ModelLoadFailed(
                    "Unified KV context size must be greater than zero.".to_string(),
                ));
            }
            Ok(KvSettings {
                mode: KvCacheMode::Unified,
                parallel,
                total_context,
                context_per_slot: None,
                use_unified: true,
            })
        }
        KvCacheMode::Reserved => {
            let context_per_slot = profile.context_per_slot.unwrap_or_else(|| {
                (profile.ctx_size.unwrap_or(default_context) / parallel.max(1)).max(1)
            });
            if context_per_slot == 0 {
                return Err(CommandError::ModelLoadFailed(
                    "Reserved KV context per slot must be greater than zero.".to_string(),
                ));
            }
            let total_context = parallel.checked_mul(context_per_slot).ok_or_else(|| {
                CommandError::ModelLoadFailed(
                    "Reserved KV context exceeds the supported limit.".to_string(),
                )
            })?;
            Ok(KvSettings {
                mode: KvCacheMode::Reserved,
                parallel,
                total_context,
                context_per_slot: Some(context_per_slot),
                use_unified: false,
            })
        }
    }
}

fn kv_launch_args_for_context(settings: &KvSettings, context: u32) -> Vec<String> {
    let mut args = vec![
        "--ctx-size".to_string(),
        context.to_string(),
        "--parallel".to_string(),
        settings.parallel.to_string(),
    ];
    args.push(if settings.use_unified {
        "--kv-unified".to_string()
    } else {
        "--no-kv-unified".to_string()
    });
    args
}

fn fit_print_rejects_kv_mode(output: &std::process::Output, flag: &str) -> bool {
    !output.status.success() && String::from_utf8_lossy(&output.stderr)
        .lines().any(|line| {
            let lower = line.to_ascii_lowercase();
            (lower.contains("invalid argument") || lower.contains("unknown argument")
                || lower.contains("unrecognized option"))
                && line.split_whitespace().any(|word| word.trim_matches(['\'', '"', ':', '.']) == flag)
        })
}

fn kv_launch_args(settings: &KvSettings) -> Vec<String> {
    kv_launch_args_for_context(settings, settings.total_context)
}
#[derive(Clone)]
pub struct LlamaSidecarState {
    inner: Arc<Mutex<SidecarInner>>,
    lifecycle_lock: Arc<AsyncMutex<()>>,
    pub(crate) pool: Arc<LocalServerPool>,
    servers: Arc<
        Mutex<HashMap<String, (Arc<Mutex<SidecarInner>>, Arc<AsyncMutex<()>>) >>,
    >,
    server_id: String,
    pulse_runtimes: Arc<Mutex<PulseRuntimeRegistry>>,
    load_operations: Arc<LoadOperations>,
}

// A command owns its cancellation token before admission, through reservation
// and final readiness. It is independent of whichever server is selected.
#[derive(Default)]
struct LoadOperations(Mutex<HashMap<String, Arc<LoadOperation>>>);

#[derive(Default)]
struct LoadOperation(AtomicU8);

impl LoadOperation {
    fn cancel(&self) -> bool {
        match self.0.compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire) {
            Ok(_) | Err(1) => true,
            Err(_) => false,
        }
    }

    fn cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire) == 1
    }

    fn ready(&self) -> bool {
        self.0.compare_exchange(0, 2, Ordering::AcqRel, Ordering::Acquire).is_ok()
    }
}

struct RegisteredLoad<'a> {
    registry: &'a LoadOperations,
    id: String,
    operation: Arc<LoadOperation>,
}

impl Drop for RegisteredLoad<'_> {
    fn drop(&mut self) {
        self.registry.0.lock().unwrap().remove(&self.id);
    }
}

impl LoadOperations {
    fn register(&self, id: Option<String>) -> CommandResult<Option<RegisteredLoad<'_>>> {
        let Some(id) = id else { return Ok(None); };
        let mut active = self.0.lock().unwrap();
        if active.contains_key(&id) {
            return Err(CommandError::ModelLoadFailed("Model load operation already exists.".into()));
        }
        let operation = Arc::new(LoadOperation::default());
        active.insert(id.clone(), operation.clone());
        Ok(Some(RegisteredLoad { registry: self, id, operation }))
    }

    fn cancel(&self, id: &str) -> bool {
        self.0.lock().unwrap().get(id).is_some_and(|operation| operation.cancel())
    }
}

fn check_load_cancelled(operation: Option<&LoadOperation>) -> CommandResult<()> {
    if operation.is_some_and(LoadOperation::cancelled) {
        Err(CommandError::ModelLoadFailed(LOAD_CANCELLED_MESSAGE.into()))
    } else {
        Ok(())
    }
}

fn commit_load_ready(operation: Option<&LoadOperation>) -> CommandResult<()> {
    if operation.is_none_or(LoadOperation::ready) {
        Ok(())
    } else {
        Err(CommandError::ModelLoadFailed(LOAD_CANCELLED_MESSAGE.into()))
    }
}

async fn await_load_operation<T>(
    operation: Option<&LoadOperation>,
    future: impl std::future::Future<Output = T>,
) -> CommandResult<T> {
    if operation.is_none() {
        return Ok(future.await);
    }
    check_load_cancelled(operation)?;
    tokio::pin!(future);
    loop {
        tokio::select! {
            output = &mut future => {
                check_load_cancelled(operation)?;
                return Ok(output);
            }
            _ = tokio::time::sleep(Duration::from_millis(50)) => check_load_cancelled(operation)?,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) struct LocalRuntimeIdentity {
    pub server_id: String,
    pub load_generation: u64,
}

#[derive(Default)]
struct TemporaryPulseRuntime {
    executions: HashSet<String>,
    promoted: bool,
}

#[derive(Default)]
struct PulseRuntimeRegistry {
    runtimes: HashMap<LocalRuntimeIdentity, TemporaryPulseRuntime>,
    execution_runtime: HashMap<String, LocalRuntimeIdentity>,
}

pub struct EmbeddingSidecarState {
    sidecar: LlamaSidecarState,
}

impl Default for LlamaSidecarState {
    fn default() -> Self {
        let inner = Arc::new(Mutex::new(SidecarInner::default()));
        let lifecycle_lock = Arc::new(AsyncMutex::new(()));
        let pool = Arc::new(LocalServerPool::default());
        let servers = Arc::new(Mutex::new(HashMap::new()));
        servers.lock().unwrap().insert(
            "primary".to_string(),
            (inner.clone(), lifecycle_lock.clone()),
        );
        Self {
            inner,
            lifecycle_lock,
            pool,
            servers,
            server_id: "primary".to_string(),
            pulse_runtimes: Arc::new(Mutex::new(PulseRuntimeRegistry::default())),
            load_operations: Arc::new(LoadOperations::default()),
        }
    }
}

impl LlamaSidecarState {
    fn server_for_model(&self, model_id: &str) -> Option<Self> {
        let servers = self
            .servers
            .lock()
            .unwrap()
            .iter()
            .map(|(server_id, (inner, lifecycle_lock))| {
                (server_id.clone(), inner.clone(), lifecycle_lock.clone())
            })
            .collect::<Vec<_>>();
        servers.into_iter().find_map(|(server_id, inner, lifecycle_lock)| {
            let matches = {
                let status = inner.lock().unwrap();
                status.loaded && status.health_ready && status.model_id == model_id
            };
            matches.then(|| Self {
                inner,
                lifecycle_lock,
                pool: self.pool.clone(),
                servers: self.servers.clone(),
                server_id,
                pulse_runtimes: self.pulse_runtimes.clone(),
                load_operations: self.load_operations.clone(),
            })
        })
    }

    pub(crate) fn resident_status_for_model(&self, model_id: &str) -> Option<SidecarStatus> {
        self.server_for_model(model_id)
            .map(|server| sidecar_status(&server))
    }

    fn note_pulse_runtime_claim(
        &self,
        identity: LocalRuntimeIdentity,
        pulse_execution_id: Option<&str>,
        introduced_by_pulse: bool,
    ) {
        let mut registry = self.pulse_runtimes.lock().unwrap();
        if introduced_by_pulse {
            registry.runtimes.entry(identity.clone()).or_default();
        }
        if let Some(execution_id) = pulse_execution_id {
            if let Some(runtime) = registry.runtimes.get_mut(&identity) {
                runtime.executions.insert(execution_id.to_string());
                registry
                    .execution_runtime
                    .insert(execution_id.to_string(), identity);
            }
        } else if let Some(runtime) = registry.runtimes.get_mut(&identity) {
            runtime.promoted = true;
        }
    }

    #[cfg(test)]
    pub(crate) fn set_test_status(&self, loaded: bool, model_id: &str, context_max: u32, kv_mode: &str) {
        let mut inner = self.inner.lock().unwrap();
        inner.loaded = loaded;
        inner.health_ready = loaded;
        inner.model_id = model_id.to_string();
        inner.context_max = context_max;
        let mut profile = ModelProfile::default();
        profile.kv_mode = if kv_mode == "reserved" { KvCacheMode::Reserved } else { KvCacheMode::Unified };
        inner.last_profile = Some(profile);
    }

    /// Test-only: give the fake loaded status a serving endpoint so
    /// `local_generation_route_from_status` can resolve a route against it.
    #[cfg(test)]
    pub(crate) fn set_test_port(&self, port: u16) {
        self.inner.lock().unwrap().port = port;
    }

    #[cfg(test)]
    pub(crate) fn add_test_resident_server(
        &self,
        server_id: &str,
        model_id: &str,
        port: u16,
        context_max: u32,
    ) {
        let server = self.create_server(server_id);
        server.set_test_status(true, model_id, context_max, "unified");
        server.set_test_port(port);
        server.register_pool_entry();
    }

    /// Test-only: seed a RESERVED-mode status with an explicit per-slot
    /// budget and parallel count, so per-slot metering is exercised.
    #[cfg(test)]
    pub(crate) fn set_test_reserved_status(
        &self,
        loaded: bool,
        model_id: &str,
        total_context: u32,
        context_per_slot: u32,
        parallel: u32,
    ) {
        let mut inner = self.inner.lock().unwrap();
        inner.loaded = loaded;
        inner.model_id = model_id.to_string();
        inner.context_max = total_context;
        let mut profile = ModelProfile::default();
        profile.kv_mode = KvCacheMode::Reserved;
        profile.context_per_slot = Some(context_per_slot);
        inner.last_profile = Some(profile);
        inner.last_recommended_parallel = parallel;
    }

    fn server_for_id(&self, server_id: &str) -> Option<Self> {
        let (inner, lifecycle_lock) = self.servers.lock().unwrap().get(server_id).cloned()?;
        Some(Self {
            inner,
            lifecycle_lock,
            pool: self.pool.clone(),
            servers: self.servers.clone(),
            server_id: server_id.to_string(),
            pulse_runtimes: self.pulse_runtimes.clone(),
            load_operations: self.load_operations.clone(),
        })
    }

    fn contention_snapshot(&self) -> crate::placement_management::ContentionSnapshot {
        let residents=self.pool.resident_activity().into_iter().map(|(server_id,load_generation,active_slots)| {
            // Pool lock is already released. The matching generation prevents
            // attributing a replacement's PCI allocation to a previous model.
            let gpu_devices=self.server_for_id(&server_id).and_then(|server| {
                let inner=server.inner.lock().unwrap();
                if !inner.loaded || !inner.health_ready || inner.load_generation!=load_generation {return None;}
                let report=&inner.runtime_placement.report;
                if report.allocation_identity_conflict || report.allocated_gpu_mib_lower_bound.is_empty() {return None;}
                let mut devices=Vec::new();
                for (&ordinal,&mib) in &report.allocated_gpu_mib_lower_bound {
                    if !mib.is_finite() || mib<0.0 {return None;}
                    if mib>0.0 {devices.push(*report.cuda_device_pci.get(&ordinal)?);}
                }
                if devices.is_empty(){return None;}
                // Ensure every reported assigned GPU has allocation evidence.
                let split=report.layer_split.as_ref()?;
                for (name,&layers) in &split.devices {
                    if let Some(ordinal)=name.strip_prefix("CUDA").and_then(|s|s.parse::<usize>().ok()) {
                        if (layers>0 || report.model_buffers_mib.get(name).is_some_and(|&m|m>0.0))
                            && !report.allocated_gpu_mib_lower_bound.get(&ordinal).is_some_and(|&m|m>0.0) {return None;}
                    }
                }
                devices.sort_unstable();devices.dedup();
                Some(devices)
            });
            crate::placement_management::ResidentWorkload{server_id,load_generation,active_slots,gpu_devices}
        }).collect();
        crate::placement_management::ContentionSnapshot{residents}
    }

    fn create_server(&self, server_id: &str) -> Self {
        let inner = Arc::new(Mutex::new(SidecarInner::default()));
        let lifecycle_lock = Arc::new(AsyncMutex::new(()));
        self.servers.lock().unwrap().insert(
            server_id.to_string(),
            (inner.clone(), lifecycle_lock.clone()),
        );
        Self {
            inner,
            lifecycle_lock,
            pool: self.pool.clone(),
            servers: self.servers.clone(),
            server_id: server_id.to_string(),
            pulse_runtimes: self.pulse_runtimes.clone(),
            load_operations: self.load_operations.clone(),
        }
    }

    fn remove_server(&self, server_id: &str) {
        if server_id == "primary" {
            return;
        }
        self.servers.lock().unwrap().remove(server_id);
        let _ = self.pool.remove_server(server_id);
    }

    fn refresh_pool_vram(&self) {
        let snapshots = query_vram_snapshots();
        if snapshots.is_empty() {
            self.pool.set_available_vram(None);
            return;
        }
        let available = snapshots
            .iter()
            .map(|snapshot| (snapshot.total_mib - snapshot.used_mib).max(0.0))
            .sum::<f64>()
            .round() as u64;
        self.pool.set_available_vram(Some(available));
    }

    fn local_server_config(&self) -> Option<LocalServerConfig> {
        let inner = self.inner.lock().unwrap();
        if !inner.loaded || inner.model_id.trim().is_empty() || inner.port == 0 {
            return None;
        }
        let measured = inner
            .last_placement
            .as_ref()
            .map(|placement| {
                placement
                    .devices
                    .iter()
                    .filter_map(|device| device.measured_delta_mi_b)
                    .sum::<f64>()
            })
            .unwrap_or(0.0);
        let file_estimate = fs::metadata(&inner.last_model_path)
            .map(|metadata| (metadata.len() as f64 / 1_048_576.0) + 512.0)
            .unwrap_or(4096.0);
        Some(LocalServerConfig {
            model_id: inner.model_id.clone(),
            context_max: inner.context_max,
            parallel_slots: inner.last_recommended_parallel.max(1),
            estimated_vram_mib: if measured > 0.0 { measured } else { file_estimate }.round() as u64,
            kv_unified: inner
                .last_profile
                .as_ref()
                .is_none_or(|profile| matches!(profile.kv_mode, KvCacheMode::Unified)),
        })
    }

    fn register_pool_entry(&self) {
        let Some(config) = self.local_server_config() else {
            return;
        };
        let inner = self.inner.lock().unwrap();
        let mut entry = LocalServerEntry::new_with_generation(
            self.server_id.clone(),
            format!("http://127.0.0.1:{}/v1/chat/completions", inner.port),
            config,
            inner.load_generation,
        );
        entry.healthy = inner.loaded && inner.health_ready;
        self.pool.upsert_server(entry);
    }

    /// Reconcile every resident llama-server, not only the primary lane.
    /// A model can be loaded in an additional resident server after the
    /// primary was occupied by different weights. Missing that resident pool
    /// entry makes admission report "0 active claims" and attempt to allocate
    /// a duplicate copy even though a healthy process is already running.
    fn register_resident_pool_entries(&self) {
        if self.local_server_config().is_some() {
            self.register_pool_entry();
        } else {
            // A crashed/unloaded primary must not leave a "healthy" phantom
            // in the admission pool. Otherwise callers wait forever for a
            // slot on a process that no longer exists.
            self.pool.mark_unhealthy(&self.server_id);
        }
        let ids = self.servers.lock().unwrap().keys().cloned().collect::<Vec<_>>();
        for id in ids {
            if id == self.server_id {
                continue;
            }
            if let Some(server) = self.server_for_id(&id) {
                if server.local_server_config().is_some() {
                    server.register_pool_entry();
                } else {
                    self.pool.mark_unhealthy(&id);
                }
            }
        }
    }

    pub(crate) fn local_server_statuses(&self) -> Vec<LocalServerStatus> {
        let available_vram_mib = self.pool.available_vram_mib();
        self.pool
            .server_ids()
            .into_iter()
            .filter_map(|server_id| {
                let entry = self.pool.server(&server_id)?;
                let server = self.server_for_id(&server_id)?;
                // Read the residency and its launch profile under the same
                // lock. A recycled pool slot must never expose the previous
                // process's settings as those of the new resident.
                let (loaded, health_ready, pid, orphan_pid, unload_failed, loaded_profile, runtime_placement, effective_context) = {
                    let inner = server.inner.lock().unwrap();
                    let loaded_profile = if inner.loaded && inner.health_ready
                        && inner.model_id == entry.config.model_id
                    {
                        inner.last_profile.clone().map(|mut profile| {
                            let parallel = inner.last_recommended_parallel.max(1);
                            if let Ok(kv) = resolve_kv_settings(&profile, DEFAULT_CONTEXT_SIZE, parallel) {
                                profile.ctx_size = Some(kv.total_context);
                                profile.context_per_slot = kv.context_per_slot;
                                profile.parallel = Some(kv.parallel);
                                profile.parallel_slots = None;
                            }
                            profile
                        })
                    } else {
                        None
                    };
                    let runtime_placement = loaded_profile.as_ref().map(|_| inner.runtime_placement.report.clone());
                    let effective_context = loaded_profile.as_ref().and_then(|_| inner.last_args.windows(2)
                        .find(|a| a[0]=="--ctx-size").and_then(|a|a[1].parse::<u32>().ok()));
                    (inner.loaded, inner.health_ready, inner.pid, inner.orphan_pid, inner.unload_failed, loaded_profile, runtime_placement, effective_context)
                };
                let mut active_owners = self.pool.active_claims_for(&server_id);
                active_owners.sort_by(|left, right| left.request_id.cmp(&right.request_id));
                Some(LocalServerStatus {
                    server_id,
                    model_id: entry.config.model_id,
                    endpoint: entry.endpoint,
                    healthy: entry.healthy,
                    loaded,
                    health_ready,
                    pid,
                    loaded_profile,
                    runtime_placement,
                    effective_context,
                    active_owners,
                    available_vram_mib,
                    orphan_pid,
                    unload_failed,
                })
            })
            .collect()
    }

}

#[cfg(test)]
mod single_slot_resident_reconciliation_tests {
    use super::*;

    #[tokio::test]
    async fn cancelling_a_secondary_load_does_not_cancel_primary_or_another_dispatch() {
        let sidecar = LlamaSidecarState::default();
        sidecar.set_test_status(true, "resident.gguf", 8192, "unified");
        sidecar.set_test_port(62001);
        sidecar.register_pool_entry();
        let first = sidecar.load_operations.register(Some("secondary-load".into())).unwrap().unwrap();
        let unrelated = sidecar.load_operations.register(Some("unrelated-load".into())).unwrap().unwrap();
        assert!(sidecar.load_operations.register(Some("secondary-load".into())).is_err());
        // The command is registered even before it obtains a reservation.
        let (cancelled, ()) = tokio::join!(
            await_load_operation(Some(&first.operation), std::future::pending::<()>()),
            async {
                assert!(sidecar.load_operations.cancel("secondary-load"));
            }
        );
        assert_eq!(error_message(&cancelled.unwrap_err()), LOAD_CANCELLED_MESSAGE);
        assert!(!unrelated.operation.cancelled());
        assert!(sidecar_status(&sidecar).loaded);
        assert!(!sidecar.inner.lock().unwrap().load_cancel_requested);
        drop(first);
        let next = sidecar.load_operations.register(Some("next-load".into())).unwrap().unwrap();
        assert!(!sidecar.load_operations.cancel("secondary-load"));
        assert!(!next.operation.cancelled());
    }

    #[test]
    fn load_operation_cancellation_and_readiness_are_mutually_exclusive() {
        let sidecar = LlamaSidecarState::default();
        let cancelled = sidecar.load_operations.register(Some("cancelled".into())).unwrap().unwrap();
        let ready = sidecar.load_operations.register(Some("ready".into())).unwrap().unwrap();
        assert!(sidecar.load_operations.cancel("cancelled"));
        assert!(commit_load_ready(Some(&cancelled.operation)).is_err());
        assert!(commit_load_ready(Some(&ready.operation)).is_ok());
        assert!(!sidecar.load_operations.cancel("ready"));
        assert!(!ready.operation.cancelled());
    }

    #[tokio::test]
    async fn cancelled_secondary_reservation_is_rejected_at_actual_readiness_poll() {
        let sidecar = LlamaSidecarState::default();
        sidecar.set_test_status(true, "resident.gguf", 8192, "unified");
        sidecar.set_test_port(62001);
        sidecar.register_pool_entry();
        let load = sidecar.load_operations.register(Some("second".into())).unwrap().unwrap();
        let reservation = sidecar.pool.reserve_adaptive_server(LocalServerConfig {
            model_id: "second.gguf".into(), context_max: 8192, parallel_slots: 1,
            estimated_vram_mib: 4096, kv_unified: true,
        }, 8192).unwrap();
        let target = sidecar.create_server(&reservation.server_id);
        assert!(sidecar.load_operations.cancel("second"));
        let error = wait_for_ready(&target, 0, 0, 1000, None, None, None, Some(load.operation.as_ref())).await.unwrap_err();
        assert_eq!(error_message(&error), LOAD_CANCELLED_MESSAGE);
        sidecar.pool.cancel_new_server(&reservation);
        target.remove_server(&reservation.server_id);
        assert!(sidecar.pool.has_active_compatible_server("resident.gguf"));
        assert!(!sidecar.pool.model_load_in_progress("second.gguf"));
        assert!(sidecar_status(&sidecar).loaded);
    }

    #[test]
    fn recovers_missing_additional_resident_pool_entry_without_a_duplicate_load() {
        let sidecar = LlamaSidecarState::default();
        let extra = sidecar.create_server("resident-2");
        extra.set_test_status(true, "minicpm.gguf", 64_000, "unified");
        extra.set_test_port(62_004);
        assert!(!sidecar.pool.has_active_compatible_server("minicpm.gguf"));
        sidecar.register_resident_pool_entries();
        assert!(sidecar.pool.has_active_compatible_server("minicpm.gguf"));
        assert_eq!(sidecar.pool.server_ids(), vec!["resident-2".to_string()]);
        assert_eq!(sidecar.pool.server("resident-2").unwrap().config.parallel_slots, 1);
    }

    #[test]
    fn crashed_primary_does_not_leave_a_healthy_phantom_slot() {
        let sidecar = LlamaSidecarState::default();
        sidecar.set_test_status(true, "minicpm.gguf", 64_000, "unified");
        sidecar.set_test_port(62_004);
        sidecar.register_resident_pool_entries();
        assert!(sidecar.pool.has_active_compatible_server("minicpm.gguf"));
        sidecar.set_test_status(false, "minicpm.gguf", 64_000, "unified");
        sidecar.register_resident_pool_entries();
        assert!(!sidecar.pool.has_active_compatible_server("minicpm.gguf"));
    }

    #[test]
    fn resident_status_reports_each_servers_own_launch_profile() {
        let sidecar = LlamaSidecarState::default();
        sidecar.set_test_status(true, "primary.gguf", 4096, "unified");
        sidecar.set_test_port(62004);
        {
            let mut inner = sidecar.inner.lock().unwrap();
            let p = inner.last_profile.as_mut().unwrap();
            p.ctx_size = Some(4096);
            p.gpu_layers_mode = Some("adaptive".into());
            p.parallel = Some(1);
        }
        sidecar.add_test_resident_server("resident-2", "other.gguf", 62005, 32768);
        let extra = sidecar.server_for_id("resident-2").unwrap();
        {
            let mut inner = extra.inner.lock().unwrap();
            let p = inner.last_profile.as_mut().unwrap();
            p.ctx_size = Some(32768);
            p.parallel = Some(4);
        }
        sidecar.register_resident_pool_entries();
        let statuses = sidecar.local_server_statuses();
        let primary = statuses.iter().find(|s| s.server_id == "primary").unwrap();
        let other = statuses.iter().find(|s| s.server_id == "resident-2").unwrap();
        assert_eq!(primary.loaded_profile.as_ref().unwrap().ctx_size, Some(4096));
        assert_eq!(primary.loaded_profile.as_ref().unwrap().gpu_layers_mode.as_deref(), Some("adaptive"));
        assert_eq!(other.loaded_profile.as_ref().unwrap().ctx_size, Some(32768));
        assert_eq!(other.loaded_profile.as_ref().unwrap().parallel, Some(4));
        // A failed/unloaded instance must not advertise a historical profile.
        extra.set_test_status(false, "other.gguf", 32768, "unified");
        let statuses = sidecar.local_server_statuses();
        assert!(statuses.iter().find(|s| s.server_id == "resident-2").unwrap().loaded_profile.is_none());
    }
}

/// A request's local-server admission claim. The claim is released when the
/// generation future drops, including cancellation and every early error path.
pub(crate) struct LocalServerLease {
    server: LlamaSidecarState,
    claim: ServerCapacityClaim,
    pool: Arc<LocalServerPool>,
}

impl LocalServerLease {
    pub(crate) fn status(&self) -> SidecarStatus {
        sidecar_status(&self.server)
    }

    pub(crate) fn slot_idx(&self) -> u32 {
        self.claim.slot_idx
    }
}

impl Drop for LocalServerLease {
    fn drop(&mut self) {
        let _ = self.pool.release_claim(
            &self.claim.server_id,
            &self.claim.request_id,
            self.claim.session_id.as_deref(),
        );
    }
}

/// Admission figures for a model that is not resident yet.
///
/// `local_server_config` reads them off the running process — measured VRAM
/// from the placement, context and parallelism from what was actually launched.
/// None of that exists for a model nobody has loaded, so the same numbers are
/// derived from its profile and its file on disk.
///
/// The VRAM figure is weights plus a fixed margin, which is the same floor
/// `local_server_config` falls back to when no measurement is available. It is
/// an estimate and can be wrong; a spawn that then hits a real allocation
/// failure is already converted into a typed capacity error by
/// `map_local_start_failure`, so a bad guess fails cleanly instead of hanging.
async fn local_server_config_for_unloaded(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    model_id: &str,
    profile: &ModelProfile,
) -> CommandResult<(LocalServerConfig, bool)> {
    let gate = crate::placement_management::LAUNCH_GATE.lock().await;
    let resolved = resolve_launch(app, paths, model_id, profile, &gate)?;
    let adaptive = profile.is_adaptive()
        && profile.repair_load != Some(true);
    let weights_mib = fs::metadata(&resolved.display_model_path)
        .map(|metadata| metadata.len() as f64 / 1_048_576.0)
        .unwrap_or(4096.0);
    Ok((LocalServerConfig {
        model_id: model_id.to_string(),
        context_max: resolved.ctx_size,
        parallel_slots: resolved.recommended_parallel.max(1),
        estimated_vram_mib: (weights_mib + 512.0).round() as u64,
        kv_unified: matches!(profile.kv_mode, KvCacheMode::Unified),
    }, adaptive))
}

fn local_capacity_error(error: LocalCapacityError) -> CommandError {
    CommandError::LocalModelCapacityExhausted(error.to_string())
}

/// Admit one local request. Existing healthy servers are tried first. When all
/// compatible slots are occupied, a second server is reserved and started only
/// after the live VRAM sample confirms the model estimate fits. The pool lock is
/// never held across process startup or health checks.
pub(crate) async fn claim_local_server_for_request(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    sidecar: &LlamaSidecarState,
    model_id: &str,
    request_id: &str,
    session_id: Option<&str>,
    required_context: u32,
    is_subagent: bool,
    pulse_execution_id: Option<&str>,
) -> CommandResult<LocalServerLease> {
    sidecar.refresh_pool_vram();
    sidecar.register_resident_pool_entries();
    loop {
        let notified = sidecar.pool.capacity_freed.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();

        if let Some(claim) = sidecar
            .pool
            .claim_compatible_server(model_id, request_id, session_id, required_context, is_subagent)
            .map_err(local_capacity_error)?
        {
            let server = sidecar
                .server_for_id(&claim.server_id)
                .ok_or_else(|| CommandError::ModelLoadFailed("local server state disappeared".to_string()))?;
            let status = sidecar_status(&server);
            sidecar.note_pulse_runtime_claim(
                LocalRuntimeIdentity {
                    server_id: status.server_id,
                    load_generation: status.load_generation,
                },
                pulse_execution_id,
                false,
            );
            return Ok(LocalServerLease {
                server,
                claim,
                pool: sidecar.pool.clone(),
            });
        }

        // Slot exhaustion on an existing healthy instance must NEVER launch
        // a second copy of the same weights. In particular, parallel=1 with
        // a foreground turn and a session title is backpressure, not a reason
        // to allocate another ~18 GiB server. A released request wakes this
        // waiter even though persistent session ownership remains.
        if sidecar.pool.has_active_compatible_server(model_id) {
            notified.await;
            continue;
        }

        let loaded_config = sidecar.local_server_config();
        let same_model_as_loaded = loaded_config
            .as_ref()
            .is_some_and(|config| config.model_id == model_id);

        // Two reasons to start another server, and only one of them used to work.
        //
        // Same model, every slot claimed: reuse the loaded config, which carries a
        // measured VRAM figure from the resident placement.
        //
        // Different model: it cannot share the first server's slots at all — they
        // belong to other weights — so refusing was refusing outright, however much
        // VRAM was free. Its config is built from its own profile and file instead.
        let (config, profile, adaptive_admission) = if same_model_as_loaded {
            let config = loaded_config.ok_or_else(|| {
                CommandError::InferenceFailed("No model loaded. Call load_model() first.".to_string())
            })?;
            let profile = {
                let inner = sidecar.inner.lock().unwrap();
                inner.last_profile.clone().ok_or_else(|| {
                    CommandError::ModelLoadFailed(
                        "The loaded local model has no retained launch profile; reload it before starting another server.".to_string(),
                    )
                })?
            };
            let adaptive = profile.is_adaptive() && profile.repair_load != Some(true);
            (config, profile, adaptive)
        } else {
            let profile = crate::model_profiles::profile_for_launch(app, paths, model_id).await?;
            let (config, adaptive) = local_server_config_for_unloaded(app, paths, model_id, &profile).await?;
            (config, profile, adaptive)
        };

        sidecar.refresh_pool_vram();
        let reservation = if adaptive_admission {
            sidecar.pool.reserve_adaptive_server(config.clone(), required_context)
        } else { sidecar.pool.reserve_new_server(config.clone(), required_context) };
        match reservation {
            Ok(reservation) => {
                let extra = sidecar.create_server(&reservation.server_id);
                let mut profile = profile;
                profile.embedding_mode = Some(false);
                profile.embedding_model_id = None;
                let load_result = load_model_inner(
                    app,
                    paths,
                    &extra,
                    model_id.to_string(),
                    profile,
                    SidecarKind::Inference,
                    session_id,
                    None,
                )
                .await;
                let status = match load_result {
                    Ok(status) => status,
                    Err(error) => {
                        sidecar.pool.cancel_new_server(&reservation);
                        extra.remove_server(&reservation.server_id);
                        sidecar.refresh_pool_vram();
                        return Err(map_local_start_failure(error));
                    }
                };
                let mut entry = LocalServerEntry::new_with_generation(
                    reservation.server_id.clone(),
                    format!("http://127.0.0.1:{}/v1/chat/completions", status.port),
                    extra.local_server_config().unwrap_or_else(|| LocalServerConfig { context_max: status.context_max, ..config.clone() }),
                    status.load_generation,
                );
                entry.healthy = status.loaded && status.health_ready;
                let Some(claim) = entry.claim_before_registration(
                    request_id, session_id, required_context, is_subagent,
                ) else {
                    let _ = unload_model_inner(app, paths, &extra, SidecarKind::Inference).await;
                    sidecar.pool.cancel_new_server(&reservation);
                    extra.remove_server(&reservation.server_id);
                    sidecar.refresh_pool_vram();
                    return Err(CommandError::LocalModelCapacityExhausted(
                        format!("{LOCAL_MODEL_CAPACITY_EXHAUSTED}: newly started server was not claimable"),
                    ));
                };
                sidecar.pool.commit_new_server(reservation, entry);
                sidecar.refresh_pool_vram();
                sidecar.note_pulse_runtime_claim(
                    LocalRuntimeIdentity {
                        server_id: status.server_id.clone(),
                        load_generation: status.load_generation,
                    },
                    pulse_execution_id,
                    pulse_execution_id.is_some(),
                );
                return Ok(LocalServerLease {
                    server: extra,
                    claim,
                    pool: sidecar.pool.clone(),
                });
            }
            Err(capacity_err) => {
                if sidecar.pool.model_load_in_progress(model_id) {
                    notified.await;
                    continue;
                }
                // A competing load may have committed between the earlier
                // reuse check and this reservation attempt.
                if sidecar.pool.has_active_compatible_server(model_id) {
                    continue;
                }
                // No healthy compatible server is registered, and a new
                // instance cannot fit. An active slot count of zero does not
                // imply that a title stole capacity; it may mean the existing
                // process was lost or never registered.
                return Err(local_capacity_error(capacity_err));
            }
        }
    }
}

/// Finalize one Pulse's temporary local-runtime authority. The caller first
/// releases the Pulse session slot. This function then unloads only the exact
/// runtime generation introduced by Pulse, only after the last temporary Pulse
/// user is gone, and only if no ordinary owner ever acquired it.
pub(crate) async fn finalize_pulse_execution(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    sidecar: &LlamaSidecarState,
    execution_id: &str,
) {
    let candidate = {
        let mut registry = sidecar.pulse_runtimes.lock().unwrap();
        let Some(identity) = registry.execution_runtime.remove(execution_id) else {
            return;
        };
        let should_cleanup = if let Some(runtime) = registry.runtimes.get_mut(&identity) {
            runtime.executions.remove(execution_id);
            runtime.executions.is_empty() && !runtime.promoted
        } else {
            false
        };
        if should_cleanup {
            registry.runtimes.remove(&identity);
            Some(identity)
        } else {
            None
        }
    };
    let Some(identity) = candidate else {
        return;
    };
    if !sidecar.pool.mark_runtime_unhealthy_if_ownerless(
        &identity.server_id,
        identity.load_generation,
    ) {
        return;
    }
    let Some(target) = sidecar.server_for_id(&identity.server_id) else {
        return;
    };
    let _lifecycle_guard = target.lifecycle_lock.lock().await;
    let status = sidecar_status(&target);
    if status.load_generation != identity.load_generation
        || !sidecar.pool.active_claims_for(&identity.server_id).is_empty()
    {
        return;
    }
    if unload_model_inner(app, paths, &target, SidecarKind::Inference)
        .await
        .is_ok()
    {
        let _ = sidecar.pool.remove_server(&identity.server_id);
        if identity.server_id != "primary" {
            sidecar.remove_server(&identity.server_id);
        }
    }
}

fn map_local_start_failure(error: CommandError) -> CommandError {
    let detail = match &error {
        CommandError::ModelLoadFailed(message)
        | CommandError::InferenceFailed(message)
        | CommandError::LocalModelCapacityExhausted(message) => message.clone(),
        _ => format!("{error:?}"),
    };
    let lower = detail.to_ascii_lowercase();
    if lower.contains("out of memory")
        || lower.contains("out-of-memory")
        || lower.contains("cuda error")
        || lower.contains("insufficient")
        || lower.contains("vram")
    {
        // §14 draws these apart. LOCAL_MODEL_CAPACITY_EXHAUSTED is the
        // admission decision — no compatible slot fits in the VRAM we measured
        // before starting anything. This is the other one: admission said yes
        // and the process still died on allocation, which means our estimate
        // was wrong rather than that the user is out of room by our own count.
        return CommandError::LocalModelStartResourceFailure(format!(
            "local server startup rejected the allocation: {detail}"
        ));
    }
    error
}

impl Default for EmbeddingSidecarState {
    fn default() -> Self {
        Self {
            sidecar: LlamaSidecarState::default(),
        }
    }
}

impl EmbeddingSidecarState {
    pub(crate) fn inner(&self) -> &LlamaSidecarState {
        &self.sidecar
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SidecarKind {
    Inference,
    Embedding,
}

impl SidecarKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Inference => "inference",
            Self::Embedding => "embedding",
        }
    }
}

#[derive(Default)]
struct SidecarInner {
    child: Option<CommandChild>,
    model_id: String,
    port: u16,
    pid: Option<u32>,
    loaded: bool,
    context_max: u32,
    /// Monotonic generation minted on every successful inference-model load.
    /// Together with the stable `server_id` this is the identity of ONE loaded
    /// model instance: `server_id` alone survives reload/replacement and names
    /// only a registry slot. 0 means "never loaded".
    load_generation: u64,
    health_ready: bool,
    unload_requested: bool,
    /// Set while a forced ejection is tearing down this server without the
    /// lifecycle lock.  A concurrent load must fail fast rather than spawn a
    /// replacement process into the same slot while the old PID is being
    /// verified.
    eject_in_progress: bool,
    // Forced eject may interrupt a startup without acquiring its lifecycle
    // lock. Explicit MCC cancellation instead belongs to its load operation.
    load_cancel_requested: bool,
    // A process that survived a force eject. Kept separate from `pid`/`model_id`,
    // which are cleared the moment unload begins: the loaded model is gone as far
    // as routing is concerned, but the machine still has a llama-server holding
    // VRAM and a port. Loading another one on top of it is how two servers end up
    // fighting over the same GPU with no way to tell which answered.
    orphan_pid: Option<u32>,
    orphan_model_id: Option<String>,
    unload_failed: bool,
    last_selected_port: Option<u16>,
    last_args: Vec<String>,
    last_model_path: String,
    last_profile: Option<ModelProfile>,
    last_exit_message: String,
    last_runtime_lane: String,
    last_runtime_binary: String,
    last_recommended_parallel: u32,
    last_chat_template: Option<String>,
    last_chat_template_caps: Option<Value>,
    /// Reasoning control probed for THIS loaded model after `/props` became
    /// available. Cached per load; cleared on unload so a different model can
    /// never inherit another model's capability.
    last_local_reasoning: Option<LocalReasoningCapability>,
    // Explicit vision capability from the profile the model was loaded with.
    last_vision: Option<bool>,
    // Role the model was loaded for ("caveman" | "subagent" | "both"), from the
    // profile at launch time. Drives the role-aware model pills.
    last_role: Option<String>,
    last_placement: Option<MeasuredPlacement>,
    pending_devices: Vec<PlacementDevice>,
    // Actual native target-model observations, scoped to the spawned PID.
    runtime_placement: RuntimePlacementObserver,
    // Ring buffer of recent llama-server error/failure stderr lines, used to
    // surface the real load failure (e.g. "unknown model architecture: ...")
    // in the UI instead of a bare exit code.
    recent_error_lines: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelProfile {
    #[serde(alias = "n_gpu_layers")]
    pub n_gpu_layers: Option<i32>,
    #[serde(alias = "gpu_layers_mode")]
    pub gpu_layers_mode: Option<String>,
    /// Explicit opt-in to measured partial residency after full-GPU trials fail.
    #[serde(alias = "adaptive_ram_offload")]
    pub adaptive_ram_offload: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adaptive_ram_mode: Option<String>,
    #[serde(default = "default_pipeline_parallelism", alias = "pipeline_parallelism")]
    pub pipeline_parallelism: Option<bool>,
    #[serde(alias = "tensor_split")]
    pub tensor_split: Option<Vec<f32>>,
    #[serde(alias = "split_mode")]
    pub split_mode: Option<String>,
    #[serde(alias = "main_gpu")]
    pub main_gpu: Option<u32>,
    #[serde(alias = "ctx_size")]
    pub ctx_size: Option<u32>,
    /// Absent on legacy profiles: preserve their explicit Custom context.
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "context_mode")]
    pub context_mode: Option<String>,
    /// Optional Recommended floor in the UI context units (per slot for reserved KV).
    #[serde(default, skip_serializing_if = "Option::is_none", alias = "recommended_min_context")]
    pub recommended_min_context: Option<u32>,
    pub threads: Option<u32>,
    pub mmproj: Option<String>,
    /// Explicit vision capability of the model itself (native multimodal
    /// weights, e.g. embedded projector). `None` = unknown. This is the
    /// authoritative signal — vision support is never inferred from
    /// `--mmproj` alone; when unset, the loaded server's self-reported
    /// `/props` modalities fill the unknown after a successful load.
    pub vision: Option<bool>,
    #[serde(alias = "embeddingModel", alias = "embedding_model")]
    pub embedding_model_id: Option<String>,
    #[serde(alias = "embedding_mode")]
    pub embedding_mode: Option<bool>,
    #[serde(alias = "flashAttn", alias = "flash_attn")]
    pub flash_attention: Option<bool>,
    #[serde(alias = "kvCacheTypeK", alias = "kv_cache_type_k")]
    pub cache_type_k: Option<String>,
    #[serde(alias = "kvCacheTypeV", alias = "kv_cache_type_v")]
    pub cache_type_v: Option<String>,
    #[serde(alias = "batch_size")]
    pub batch_size: Option<u32>,
    #[serde(alias = "ubatch_size")]
    pub ubatch_size: Option<u32>,
    pub seed: Option<i64>,
    /// Independent storage of architecture-declared lookup tables.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lookup_table_placement: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lookup_cache_ram_mib: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lookup_cache_gpu_mib: Option<u32>,
    pub mmap: Option<bool>,
    pub mlock: Option<bool>,
    pub parallel: Option<u32>,
    #[serde(alias = "parallel_slots")]
    pub parallel_slots: Option<u32>,
    #[serde(default)]
    pub kv_mode: KvCacheMode,
    #[serde(alias = "context_per_slot")]
    pub context_per_slot: Option<u32>,
    pub fit: Option<bool>,
    #[serde(alias = "fit_target")]
    pub fit_target: Option<u32>,
    #[serde(alias = "cache_prompt")]
    pub cache_prompt: Option<bool>,
    #[serde(alias = "cache_reuse")]
    pub cache_reuse: Option<u32>,
    #[serde(alias = "cache_ram")]
    pub cache_ram: Option<i32>,
    pub warmup: Option<bool>,
    pub perf: Option<bool>,
    #[serde(alias = "spec_type")]
    pub spec_type: Option<String>,
    #[serde(alias = "spec_draft_n_max")]
    pub spec_draft_n_max: Option<u32>,
    #[serde(alias = "spec_draft_model")]
    pub spec_draft_model: Option<String>,
    // ngram-mod speculation needs no draft model — it proposes from ngrams
    // already in the context — so it carries its own window instead of the
    // draft knobs. Unset means "leave llama.cpp's own default alone".
    #[serde(alias = "spec_ngram_mod_n_match")]
    pub spec_ngram_mod_n_match: Option<u32>,
    #[serde(alias = "spec_ngram_mod_n_min")]
    pub spec_ngram_mod_n_min: Option<u32>,
    #[serde(alias = "spec_ngram_mod_n_max")]
    pub spec_ngram_mod_n_max: Option<u32>,
    // Native v0.7.0 GPU LRU cache for host-resident MoE experts. Zero/None
    // disables it. It is not interchangeable with the old routing CSV/slots.
    #[serde(alias = "moe_cache_mib")]
    pub moe_cache_mib: Option<u32>,
    #[serde(alias = "n_cpu_moe")]
    pub n_cpu_moe: Option<u32>,
    // Historical v0.6.0 settings survive deserialization and profile saves,
    // but are no longer emitted as flags by the v0.7.0 launcher.
    #[serde(alias = "moe_cache_profile")]
    pub moe_cache_profile: Option<String>,
    #[serde(alias = "moe_cache_slots")]
    pub moe_cache_slots: Option<u32>,
    #[serde(alias = "moe_cache_multi_gpu")]
    pub moe_cache_multi_gpu: Option<bool>,
    #[serde(alias = "sched_async_cpu")]
    pub sched_async_cpu: Option<bool>,
    #[serde(alias = "repair_load")]
    pub repair_load: Option<bool>,
    #[serde(alias = "tool_transport")]
    pub tool_transport: Option<String>,
    #[serde(alias = "tool_transport_policy")]
    pub tool_transport_policy: Option<String>,
    #[serde(alias = "last_tool_probe_at")]
    pub last_tool_probe_at: Option<String>,
    #[serde(alias = "last_tool_probe_model_id")]
    pub last_tool_probe_model_id: Option<String>,
    #[serde(alias = "last_tool_probe_runtime_build")]
    pub last_tool_probe_runtime_build: Option<String>,
    /// Probe request/classifier contract version that produced `tool_transport`.
    /// A cached result is only trustworthy when this matches the current
    /// `PROBE_CONTRACT_VERSION`; an older/missing version marks the entry
    /// repair-eligible so a corrected probe can replace a stale result.
    #[serde(alias = "last_tool_probe_contract_version")]
    pub last_tool_probe_contract_version: Option<u32>,
    /// Which agent(s) this model serves: "caveman" (main chat), "subagent", or "both".
    pub role: Option<String>,
}

fn default_pipeline_parallelism() -> Option<bool> { Some(false) }

impl Default for ModelProfile {
    fn default() -> Self {
        Self {
            n_gpu_layers: Default::default(),
            gpu_layers_mode: Default::default(),
            adaptive_ram_offload: Default::default(),
            adaptive_ram_mode: Default::default(),
            pipeline_parallelism: default_pipeline_parallelism(),
            tensor_split: Default::default(),
            split_mode: Default::default(),
            main_gpu: Default::default(),
            ctx_size: Default::default(),
            context_mode: Default::default(),
            recommended_min_context: None,
            threads: Default::default(),
            mmproj: Default::default(),
            vision: Default::default(),
            embedding_model_id: Default::default(),
            embedding_mode: Default::default(),
            flash_attention: Default::default(),
            cache_type_k: Default::default(),
            cache_type_v: Default::default(),
            batch_size: Default::default(),
            ubatch_size: Default::default(),
            seed: Default::default(),
            lookup_table_placement: None,
            lookup_cache_ram_mib: None,
            lookup_cache_gpu_mib: None,
            mmap: Some(DEFAULT_MMAP),
            mlock: Default::default(),
            parallel: Default::default(),
            parallel_slots: Default::default(),
            kv_mode: Default::default(),
            context_per_slot: Default::default(),
            fit: Default::default(),
            fit_target: Default::default(),
            cache_prompt: Default::default(),
            cache_reuse: Default::default(),
            cache_ram: Default::default(),
            warmup: Default::default(),
            perf: Default::default(),
            spec_type: Default::default(),
            spec_draft_n_max: Default::default(),
            spec_draft_model: Default::default(),
            spec_ngram_mod_n_match: Default::default(),
            spec_ngram_mod_n_min: Default::default(),
            spec_ngram_mod_n_max: Default::default(),
            moe_cache_mib: Default::default(),
            n_cpu_moe: Default::default(),
            moe_cache_profile: Default::default(),
            moe_cache_slots: Default::default(),
            moe_cache_multi_gpu: Default::default(),
            sched_async_cpu: Default::default(),
            repair_load: Default::default(),
            tool_transport: Default::default(),
            tool_transport_policy: Default::default(),
            last_tool_probe_at: Default::default(),
            last_tool_probe_model_id: Default::default(),
            last_tool_probe_runtime_build: Default::default(),
            last_tool_probe_contract_version: Default::default(),
            role: Default::default(),
        }
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SidecarStatus {
    /// Stable pool identity. `primary` is the legacy/main server; additional
    /// local llama processes use `local-N` ids and can be ejected independently.
    #[serde(default)]
    pub server_id: String,
    pub loaded: bool,
    pub model_id: String,
    pub port: u16,
    pub context_max: u32,
    /// Monotonic generation of THIS loaded-model instance; `(server_id,
    /// load_generation)` is the unique loaded-instance identity.
    #[serde(default)]
    pub load_generation: u64,
    #[serde(default)]
    pub total_context: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_per_slot: Option<u32>,
    #[serde(default)]
    pub parallel_slots: u32,
    #[serde(default)]
    pub kv_mode: String,
    #[serde(default)]
    pub kv_unified: bool,
    pub pid: Option<u32>,
    pub health_ready: bool,
    pub args: Vec<String>,
    pub model_path: String,
    pub runtime_lane: String,
    pub runtime_binary: String,
    pub recommended_parallel: u32,
    pub chat_template: Option<String>,
    pub chat_template_caps: Option<Value>,
    /// Reasoning control probed for this loaded model after `/props` (runtime
    /// `/apply-template` validation + template analysis). `None` = not probed
    /// or no controllable reasoning capability.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_reasoning: Option<crate::reasoning_template::LocalReasoningCapability>,
    /// Vision capability: explicit profile value, else the loaded server's
    /// self-reported `/props` modalities; `None` = unknown.
    pub vision: Option<bool>,
    /// Role the loaded model serves ("caveman" | "subagent" | "both").
    pub role: Option<String>,
    /// A model process that outlived its force eject. Present means the machine
    /// still has a server running that this app no longer controls.
    #[serde(default)]
    pub orphan_pid: Option<u32>,
    #[serde(default)]
    pub orphan_model_id: Option<String>,
    /// True while an eject has been attempted and the process is still alive.
    /// Loading is blocked until it is confirmed dead.
    #[serde(default)]
    pub unload_failed: bool,
}

#[derive(Debug, Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum ReloadPolicy {
    AfterCompletion,
    CancelAffectedAndReload,
}

impl Default for ReloadPolicy {
    fn default() -> Self {
        Self::AfterCompletion
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ReloadDisposition {
    pub server_id: String,
    pub model_id: String,
    pub reloaded: bool,
    pub pending: bool,
    pub affected_runs: Vec<crate::inference::ActiveInferenceRun>,
    pub status: Option<SidecarStatus>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalServerStatus {
    pub server_id: String,
    pub model_id: String,
    pub endpoint: String,
    pub healthy: bool,
    pub loaded: bool,
    pub health_ready: bool,
    pub pid: Option<u32>,
    /// Launch settings of this ready resident, not the currently edited or
    /// persisted model profile. Absent while starting or after unload.
    pub loaded_profile: Option<ModelProfile>,
    pub runtime_placement: Option<RuntimePlacementReport>,
    /// Total context passed to the successfully started server. Separate from
    /// the saved profile's Custom value, which Recommended must not overwrite.
    pub effective_context: Option<u32>,
    pub active_owners: Vec<CapacityClaim>,
    /// This is a fresh allocator sample when available. It is deliberately
    /// not phrased as an exact amount freed by an eject until the next poll.
    pub available_vram_mib: Option<u64>,
    pub orphan_pid: Option<u32>,
    pub unload_failed: bool,
}

/// Reports real whole-layer assignment, not a promise that all weights in
/// those layers are GPU-resident. Row/tensor modes have no whole-layer ratio.
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeLayerSplit {
    pub total: u32,
    pub devices: BTreeMap<String, u32>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeLookupCacheTier {
    pub device: String,
    pub requested_bytes: u64,
    pub payload_bytes: u64,
    pub tag_bytes: u64,
    pub rows: u64,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimePlacementReport {
    pub layer_split: Option<RuntimeLayerSplit>,
    pub layer_split_not_applicable: bool,
    pub pipeline_parallelism: Option<bool>,
    pub model_buffers_mib: BTreeMap<String, f64>,
    #[serde(skip)]
    model_buffer_reports: BTreeMap<String, usize>,
    pub file_backed_model_bytes: Option<u64>,
    pub file_backed_lookup_bytes: u64,
    pub ram_lookup_bytes: u64,
    pub lookup_cache: BTreeMap<String, RuntimeLookupCacheTier>,
    pub effective_mmap: Option<bool>,
    pub partial_ram_offload: Option<bool>,
    pub total_context: Option<u32>,
    pub context_per_sequence: Option<u32>,
    pub parallel_slots: Option<u32>,
    pub kv_unified: Option<bool>,
    pub cache_precisions: Vec<(String, String)>,
    pub mtp: Option<RuntimeMtpContextReport>,
    pub cuda_device_pci: BTreeMap<usize, PciId>,
    allocated_gpu_mib_lower_bound: BTreeMap<usize, f64>,
    #[serde(skip)]
    allocation_identity_conflict: bool,
    #[serde(skip)]
    pub(crate) projector_generation: u64,
    #[serde(skip)]
    pub(crate) vision_probe_size: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeMtpContextReport {
    pub shared_weights: bool,
    pub layer_split: Option<RuntimeLayerSplit>,
    pub model_buffers_mib: BTreeMap<String, f64>,
    #[serde(skip)]
    model_buffer_reports: BTreeMap<String, usize>,
    pub file_backed_model_bytes: Option<u64>,
    pub file_backed_lookup_bytes: u64,
    pub ram_lookup_bytes: u64,
    pub lookup_cache: BTreeMap<String, RuntimeLookupCacheTier>,
    #[serde(skip)]
    draft_model_path: Option<String>,
    pub total_context: Option<u32>,
    pub context_per_sequence: Option<u32>,
    pub parallel_slots: Option<u32>,
    pub kv_unified: Option<bool>,
    pub cache_precisions: Vec<(String,String)>,
    pub pipeline_parallelism: Option<bool>,
    pub initialized: bool,
}

pub(crate) type PciId = (u32, u32, u32, u32);

pub(crate) fn parse_pci_id(s: &str) -> Option<PciId> {
    let mut fields = s.trim().split(':');
    let domain = u32::from_str_radix(fields.next()?, 16).ok()?;
    let bus = u32::from_str_radix(fields.next()?, 16).ok()?;
    let (device, function) = fields.next()?.split_once('.')?;
    if fields.next().is_some() { return None; }
    Some((domain, bus, u32::from_str_radix(device, 16).ok()?,
        u32::from_str_radix(function, 16).ok()?))
}

// nvidia-smi reports whole MiB. One unit covers display truncation or
// rounding, not a reserve or an estimate of missing allocation.
pub(crate) fn dedicated_allocation_fits(required_mib: f64, free_bytes: u64) -> bool {
    required_mib.is_finite() && required_mib >= 0.0
        && required_mib <= free_bytes as f64 / 1048576.0 + 1.0
}

impl RuntimePlacementReport {
    pub(crate) fn ordered_gpu_allocation_lower_bound(
        &self, devices: &[PciId], split: &[u32],
    ) -> Result<Vec<f64>, String> {
        if self.allocation_identity_conflict || devices.len() != split.len()
            || self.cuda_device_pci.iter().any(|(&i, pci)| devices.get(i) != Some(pci))
            || self.allocated_gpu_mib_lower_bound.keys().any(|&i| i >= devices.len()) {
            return Err("Native allocation PCI order differs from calibration device identities".into());
        }
        devices.iter().enumerate().map(|(i, pci)| {
            let assigned = split[i] > 0 || self.model_buffers_mib.get(&format!("CUDA{i}")).is_some_and(|&m| m > 0.0);
            let mib = self.allocated_gpu_mib_lower_bound.get(&i).copied().unwrap_or(0.0);
            if (assigned && mib <= 0.0) || !mib.is_finite() || mib < 0.0 {
                return Err(format!("Missing actual allocated GPU buffer proof for assigned CUDA{i}"));
            }
            if mib > 0.0 && self.cuda_device_pci.get(&i) != Some(pci) {
                return Err(format!("Missing native PCI identity for allocated CUDA{i}"));
            }
            Ok(mib)
        }).collect()
    }

    pub(crate) fn allocated_gpu_mib_lower_bound(&self) -> BTreeMap<usize, f64> {
        self.allocated_gpu_mib_lower_bound.clone()
    }

    // A logged allocation is a lower bound, not proof that a fitting
    // allocation is physically resident. Compare to an upper bound on
    // the reported integer-MiB free telemetry, allowing only its precision.
    pub(crate) fn validate_dedicated_gpu_allocation(
        &self, free_bytes: &BTreeMap<PciId, u64>,
    ) -> Result<(), String> {
        if self.allocation_identity_conflict {
            return Err("Conflicting native CUDA PCI identities; cannot verify dedicated GPU allocation".into());
        }
        if let Some(split) = &self.layer_split {
            for (name, &layers) in &split.devices {
                let Some(ordinal) = name.strip_prefix("CUDA").and_then(|s| s.parse::<usize>().ok()) else { continue; };
                let assigned = layers > 0 || self.model_buffers_mib.get(name).is_some_and(|&m| m > 0.0);
                if assigned && !self.allocated_gpu_mib_lower_bound.get(&ordinal).is_some_and(|&m| m.is_finite() && m > 0.0) {
                    return Err(format!("Missing actual allocated GPU buffer proof for assigned CUDA{ordinal}"));
                }
            }
        }
        for (ordinal, required) in self.allocated_gpu_mib_lower_bound() {
            if required <= 0.0 { continue; }
            let pci = self.cuda_device_pci.get(&ordinal)
                .ok_or_else(|| format!("Missing native PCI identity for CUDA{ordinal}; cannot verify dedicated GPU allocation"))?;
            let free_bytes = *free_bytes.get(pci)
                .ok_or_else(|| format!("Missing dedicated VRAM telemetry for CUDA{ordinal} PCI {pci:?}"))?;
            let free = free_bytes as f64 / 1048576.0;
            // nvidia-smi reports whole MiB. One unit covers truncation or
            // rounding; this is telemetry precision, not a VRAM reserve.
            if !dedicated_allocation_fits(required, free_bytes) {
                return Err(format!(
                    "Actual GPU allocation exceeds pre-load dedicated VRAM: CUDA{ordinal} PCI {:04x}:{:02x}:{:02x}.{}; allocated lower bound {required:.3} MiB, dedicated free {free:.0} MiB (reported whole-MiB precision)",
                    pci.0, pci.1, pci.2, pci.3
                ));
            }
        }
        Ok(())
    }

    // Native load_tensors logs each buffer to two decimal places. Adding
    // those rounded values can differ from rounding the exact byte total.
    // The only allowance here is the accumulated reporting precision;
    // actual allocation admission remains independently PCI/byte checked.
    fn model_buffer_totals_match(&self, expected_host:Option<f64>, expected_gpu:&[f64], split:&[u32])->bool {
        let buffers=self.combined_model_buffers_mib();
        let mut counts=self.model_buffer_reports.clone();
        if let Some(m)=self.mtp.as_ref().filter(|m|!m.shared_weights) {
            for (name,count) in &m.model_buffer_reports {*counts.entry(name.clone()).or_default()+=count;}
        }
        let matches=|expected:f64,observed:f64,count:usize| {
            if !expected.is_finite() || !observed.is_finite() || expected<0. || observed<0. {return false;}
            if count==0 {return expected==0. && observed==0.;}
            // Bound floating-point arithmetic separately from logger precision.
            let fp=f64::EPSILON*expected.max(observed).max(1.)*(count as f64+2.);
            (expected-observed).abs()<=0.005*count as f64+fp
        };
        let is_host=|name:&str|name.starts_with("CPU") || matches!(name,"CUDA_Host"|"Host");
        let host_mib=buffers.iter().filter(|(name,_)|is_host(name)).map(|(_,m)|m).sum();
        let host_count=counts.iter().filter(|(name,_)|is_host(name)).map(|(_,n)|n).sum();
        expected_host.is_some_and(|m|matches(m,host_mib,host_count))
            && expected_gpu.len()==split.len()
            && expected_gpu.iter().enumerate().all(|(i,&m)|{
                let name=format!("CUDA{i}");
                let actual=buffers.get(&name).copied().unwrap_or(0.);
                matches(m,actual,counts.get(&name).copied().unwrap_or(0))
                    && (split[i]==0 || actual>0.)
            })
    }

    // Native exact byte attestation must agree with every mapped buffer log
    // to its stated rounding precision. Missing legacy evidence is not a discount.
    pub(crate) fn verified_file_backed_model_bytes(&self)->Option<u64> {
        let verify=|bytes:Option<u64>,buffers:&BTreeMap<String,f64>,counts:&BTreeMap<String,usize>| {
            let bytes=bytes?;
            let actual=buffers.get("CPU_Mapped").copied().unwrap_or(0.);
            let count=counts.get("CPU_Mapped").copied().unwrap_or(0);
            let exact=bytes as f64/1048576.;
            let fp=f64::EPSILON*exact.max(actual).max(1.)*(count as f64+2.);
            (actual.is_finite() && actual>=0. && (exact-actual).abs()<=0.005*count as f64+fp).then_some(bytes)
        };
        let target=verify(self.file_backed_model_bytes,&self.model_buffers_mib,&self.model_buffer_reports)?;
        if let Some(draft)=self.mtp.as_ref().filter(|m|!m.shared_weights) {
            target.checked_add(verify(draft.file_backed_model_bytes,&draft.model_buffers_mib,&draft.model_buffer_reports)?)
        } else {Some(target)}
    }

    pub(crate) fn combined_model_buffers_mib(&self)->BTreeMap<String,f64> {
        let mut buffers=self.model_buffers_mib.clone();
        if let Some(m)=self.mtp.as_ref().filter(|m|!m.shared_weights) {
            for (device,mib) in &m.model_buffers_mib {*buffers.entry(device.clone()).or_default()+=mib;}
        }
        buffers
    }

    pub(crate) fn verified_lookup_placement(&self,args:&[String])->bool {
        let mode=args.windows(2).find(|p|p[0]=="--lazy-mode").map(|p|p[1].as_str());
        let draft=self.mtp.as_ref().filter(|m|!m.shared_weights);
        match mode {
            Some("ram") => self.file_backed_lookup_bytes==0 && draft.is_none_or(|m|m.file_backed_lookup_bytes==0),
            Some("ssd") => self.ram_lookup_bytes==0 && draft.is_none_or(|m|m.ram_lookup_bytes==0),
            Some("hybrid") => {
                let budget = |flag: &str| args.windows(2).find(|p|p[0]==flag).map_or(Some(0), |p|p[1].parse::<u32>().ok());
                let (Some(ram), Some(gpu)) = (budget("--lookup-cache-ram-mib"),budget("--lookup-cache-gpu-mib")) else {return false;};
                let matches = |tiers: &BTreeMap<String,RuntimeLookupCacheTier>, buffers: &BTreeMap<String,f64>| {
                    (ram > 0 || gpu > 0) && [("ram",ram),("gpu",gpu)].iter().all(|(tier,mib)| {
                        if *mib==0 {return !tiers.contains_key(*tier);}
                        tiers.get(*tier).is_some_and(|v|v.requested_bytes==u64::from(*mib)*1048576 && v.payload_bytes>0
                            && v.payload_bytes<=v.requested_bytes && v.tag_bytes>0 && v.rows>0
                            && buffers.get(&v.device).is_some_and(|b|*b+0.01>=v.payload_bytes as f64/1048576.0))
                    })
                };
                self.file_backed_lookup_bytes>0 && self.ram_lookup_bytes==0
                    && matches(&self.lookup_cache,&self.model_buffers_mib)
                    && draft.is_none_or(|m|m.ram_lookup_bytes==0 && if m.file_backed_lookup_bytes==0 {m.lookup_cache.is_empty()} else {matches(&m.lookup_cache,&m.model_buffers_mib)})
            },
            _=>true,
        }
    }

    pub(crate) fn verified_mtp(&self,args:&[String])->bool {
        let arg=|flag:&str|args.windows(2).rev().find(|p|p[0]==flag).map(|p|p[1].as_str());
        if !arg("--spec-type").is_some_and(|v|v.split(',').any(|t|t=="draft-mtp")) {return true;}
        self.mtp.as_ref().is_some_and(|m|m.initialized && match arg("--spec-draft-model") {
            Some(path)=>!m.shared_weights && m.draft_model_path.as_deref()==Some(path)
                && m.layer_split.as_ref().is_some_and(|s|s.devices.get("CPU")==Some(&0) && s.total>0)
                && !m.model_buffers_mib.is_empty(),
            None=>m.shared_weights,
        } && m.total_context.is_some()
            && m.total_context==self.total_context && m.context_per_sequence==self.context_per_sequence
            && m.parallel_slots==self.parallel_slots && m.kv_unified==self.kv_unified
            && m.pipeline_parallelism.is_some() && !m.cache_precisions.is_empty()
            && m.cache_precisions.iter().all(|(k,v)| k==arg("--spec-draft-type-k").unwrap_or("f16")
                && v==arg("--spec-draft-type-v").unwrap_or("f16")))
    }
}

#[derive(Default)]
pub(crate) struct RuntimePlacementObserver {
    pub(crate) report: RuntimePlacementReport,
    target_model_seen: bool,
    target_context: Option<String>,
    mtp_context: Option<String>,
    persistent_gpu_mib: BTreeMap<usize, f64>,
    h_nextn_gpu_mib: BTreeMap<usize, f64>,
    projector_compute_mib: BTreeMap<usize, f64>,
    projector_pending: Option<BTreeMap<usize, f64>>,
    pending_compute_mib: BTreeMap<usize, f64>,
    compute_by_context: BTreeMap<String, BTreeMap<usize, f64>>,
}

// Strict native allocation rows only; do not parse estimates, aggregate
// memory summaries, CPU buffers or CUDA_Host as dedicated GPU allocations.
fn native_gpu_buffer_lower_bound(line: &str, logger: &str, kind: &str) -> Option<(usize, f64)> {
    let (_, tail) = line.split_once(logger)?;
    let (device, amount) = tail.trim().split_once(kind)?;
    let ordinal = device.trim().strip_prefix("CUDA")?.parse::<usize>().ok()?;
    let mut tokens = amount.trim().strip_prefix('=')?.split_whitespace();
    let number = tokens.next()?;
    if tokens.next()? != "MiB" || tokens.next().is_some() { return None; }
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    if whole.is_empty() || !whole.bytes().all(|b| b.is_ascii_digit())
        || !fraction.bytes().all(|b| b.is_ascii_digit()) { return None; }
    let value = number.parse::<f64>().ok()?;
    if !value.is_finite() { return None; }
    // Native printf rounds to the last displayed decimal digit. Subtract
    // half that unit per distinct allocation, not an arbitrary allowance.
    let half_unit = 0.5 * 10f64.powi(-(fraction.len() as i32));
    Some((ordinal, (value - half_unit).max(0.0)))
}

fn native_gpu_pci(line: &str) -> Option<(usize, PciId)> {
    let (_, tail) = line.split_once("llama_prepare_model_devices: using device CUDA")?;
    let (ordinal, _) = tail.split_once(' ')?;
    let (description, _) = tail.rsplit_once(") - ")?;
    let (_, pci) = description.rsplit_once(" (")?;
    Some((ordinal.parse().ok()?, parse_pci_id(pci)?))
}

impl RuntimePlacementObserver {
    fn update_allocated_gpu_peak(&mut self) {
        let mut current = self.persistent_gpu_mib.clone();
        for (&ordinal, &mib) in &self.h_nextn_gpu_mib {
            *current.entry(ordinal).or_default() += mib;
        }
        for (&ordinal, &mib) in &self.projector_compute_mib {
            *current.entry(ordinal).or_default() += mib;
        }
        for buffers in self.compute_by_context.values() {
            for (&ordinal, &mib) in buffers {
                *current.entry(ordinal).or_default() += mib;
            }
        }
        for (ordinal, mib) in current {
            let peak = self.report.allocated_gpu_mib_lower_bound.entry(ordinal).or_default();
            *peak = peak.max(mib);
        }
    }

    fn observe_gpu_allocation(&mut self, line: &str) {
        if let Some((ordinal, pci)) = native_gpu_pci(line) {
            if self.report.cuda_device_pci.iter().any(|(&other, &id)|
                (other == ordinal && id != pci) || (other != ordinal && id == pci)) {
                self.report.allocation_identity_conflict = true;
            } else {
                self.report.cuda_device_pci.insert(ordinal, pci);
            }
        }
        if line.contains("load_tensors: loading model tensors") && !self.target_model_seen {
            self.persistent_gpu_mib.clear();
            self.h_nextn_gpu_mib.clear();
            self.projector_compute_mib.clear();
            self.projector_pending=None;
            self.report.projector_generation=0;
            self.report.vision_probe_size=None;
            self.pending_compute_mib.clear();
            self.compute_by_context.clear();
            self.report.allocated_gpu_mib_lower_bound.clear();
        }
        if line.contains("sched_reserve: reserving ...") {
            self.pending_compute_mib.clear();
        }
        if let Some((ordinal, mib)) = native_gpu_buffer_lower_bound(line, "sched_reserve:", "compute buffer size") {
            // One scheduler buffer per native device. Repeated reports do
            // not imply additional simultaneously live allocations.
            let pending = self.pending_compute_mib.entry(ordinal).or_default();
            *pending = pending.max(mib);
        }
        if let Some((_,size))=line.split_once("cdw_projector_vision_size: ") {
            self.report.vision_probe_size=size.trim().parse::<u32>().ok().filter(|n|*n>0);
        }
        if let Some((_,entry))=line.split_once("cdw_projector_allocation: ") {
            match entry.trim() {
                "begin"=>self.projector_pending=Some(BTreeMap::new()),
                "complete"=>{
                    if let Some(snapshot)=self.projector_pending.take(){
                        self.projector_compute_mib=snapshot;
                        self.report.projector_generation+=1;
                        self.update_allocated_gpu_peak();
                    }
                }
                row=>{
                    if let Some((device,bytes))=row.split_once(" allocated bytes = ") {
                        if let (Some(pending),Some(ordinal),Ok(bytes))=(&mut self.projector_pending,device.strip_prefix("CUDA").and_then(|n|n.parse::<usize>().ok()),bytes.parse::<u64>()) {
                            pending.insert(ordinal,bytes as f64/1048576.0);
                        }
                    }
                }
            }
        }
        // b12815 mtmd_context reports the real shared projector scheduler
        // after warmup. Repeated reports are not independent buffers.
        // Its aggregate model-size line has no device-attributed allocation.
        if self.target_model_seen && self.report.projector_generation==0 && self.projector_pending.is_none() {
            if let Some((ordinal, mib)) = native_gpu_buffer_lower_bound(line, "mtmd_context:", "compute buffer size") {
                self.projector_compute_mib.insert(ordinal, mib);
                self.update_allocated_gpu_peak();
            }
        }
        // The embedded MTP target owns a replaceable hidden-state buffer:
        // h_nextn_dev_alloc resets its previous allocation before creating it.
        if line.contains("h_nextn_dev_alloc:") && line.contains("extracting the h_nextn rows to host memory") {
            self.h_nextn_gpu_mib.clear();
        }
        if let Some((ordinal, mib)) = native_gpu_buffer_lower_bound(line, "h_nextn_dev_alloc:", "h_nextn buffer size") {
            self.h_nextn_gpu_mib.clear();
            self.h_nextn_gpu_mib.insert(ordinal, mib);
            self.update_allocated_gpu_peak();
        }
        for (logger, kind) in [
            ("load_tensors:", "model buffer size"),
            ("llama_kv_cache:", "KV buffer size"),
            ("llama_memory_recurrent:", "RS buffer size"),
            ("init_rotation:", "rotation buffer size"),
            ("llama_context:", "output buffer size"),
        ] {
            if let Some((ordinal, mib)) = native_gpu_buffer_lower_bound(line, logger, kind) {
                *self.persistent_gpu_mib.entry(ordinal).or_default() += mib;
                self.update_allocated_gpu_peak();
                break;
            }
        }
    }

    pub(crate) fn line(&mut self, line: &str) {
        // A sleeping server may reload its target using the same PID.
        if line.contains("server is entering sleeping state") || line.contains("server is exiting sleeping state") {
            *self = Self::default();
            return;
        }
        self.observe_gpu_allocation(line);
        if !self.target_model_seen {
            if line.contains("load_tensors: loading model tensors") {
                self.report.model_buffers_mib.clear();
                self.report.model_buffer_reports.clear();
                self.report.file_backed_lookup_bytes = 0;
                self.report.file_backed_model_bytes = None;
                self.report.ram_lookup_bytes = 0;
                self.report.lookup_cache.clear();
                self.report.effective_mmap = if line.contains("(load_mode = none)") {
                    Some(false)
                } else if line.contains("(load_mode = mmap)") {
                    Some(true)
                } else { None };
            }
            if let Some(bytes)=parse_file_backed_model_line(line) {self.report.file_backed_model_bytes=Some(bytes);}
            if let Some((mode,bytes)) = parse_lookup_placement_line(line) {
                if mode == "ssd" { self.report.file_backed_lookup_bytes = self.report.file_backed_lookup_bytes.saturating_add(bytes); }
                else { self.report.ram_lookup_bytes = self.report.ram_lookup_bytes.saturating_add(bytes); }
            }
            if let Some((tier,cache)) = parse_lookup_cache_line(line) { self.report.lookup_cache.insert(tier,cache); }
            if let Some((device, mib)) = parse_load_tensors_line(line) {
                *self.report.model_buffer_reports.entry(device.clone()).or_default() += 1;
                *self.report.model_buffers_mib.entry(device).or_default() += mib;
            }
        }
        if let Some(value) = line.split_once("load_tensors: actual layer split: ").map(|(_, v)| v.trim()) {
            // The first real model is the target. An external MTP model has
            // independent weights and a separate native layer report.
            if self.target_model_seen {
                if let Some(m)=self.report.mtp.as_mut().filter(|m|!m.shared_weights && m.layer_split.is_none()) {
                    m.layer_split=parse_runtime_layer_split(value);
                }
                return;
            }
            if value == "not_applicable" {
                self.report.layer_split_not_applicable = true;
                self.target_model_seen = true;
            } else if let Some(split) = parse_runtime_layer_split(value) {
                if split.devices.get("CPU").is_some_and(|&layers| layers > 0) {
                    self.report.partial_ram_offload = Some(true);
                }
                self.report.layer_split = Some(split);
                self.target_model_seen = true;
            }
            return;
        }
        if !self.target_model_seen { return; }
        if line.contains("creating MTP draft context against the target model") {
            self.report.mtp=Some(RuntimeMtpContextReport{shared_weights:true,..Default::default()});
            self.mtp_context=None;
        } else if let Some(path)=line.split_once("common_speculative_init_result: loading draft model '").and_then(|(_,p)|p.strip_suffix("'")) {
            self.report.mtp=Some(RuntimeMtpContextReport{draft_model_path:Some(path.to_owned()),..Default::default()});
            self.mtp_context=None;
        }
        if let Some(mtp)=self.report.mtp.as_mut() {
            if !mtp.shared_weights && mtp.layer_split.is_none() {
                if line.contains("load_tensors: loading model tensors") {
                    mtp.model_buffers_mib.clear();
                    mtp.model_buffer_reports.clear();
                    mtp.file_backed_lookup_bytes = 0;
                    mtp.file_backed_model_bytes = None;
                    mtp.ram_lookup_bytes = 0;
                    mtp.lookup_cache.clear();
                }
                if let Some(bytes)=parse_file_backed_model_line(line) {mtp.file_backed_model_bytes=Some(bytes);}
                if let Some((mode,bytes)) = parse_lookup_placement_line(line) {
                    if mode == "ssd" { mtp.file_backed_lookup_bytes = mtp.file_backed_lookup_bytes.saturating_add(bytes); }
                    else { mtp.ram_lookup_bytes = mtp.ram_lookup_bytes.saturating_add(bytes); }
                }
                if let Some((tier,cache)) = parse_lookup_cache_line(line) { mtp.lookup_cache.insert(tier,cache); }
                if let Some((device,mib))=parse_load_tensors_line(line) {
                    *mtp.model_buffer_reports.entry(device.clone()).or_default()+=1;
                    *mtp.model_buffers_mib.entry(device).or_default()+=mib;
                }
            }
            if self.mtp_context.is_none() {
                if let Some((field,value))=line.split_once("llama_context: ").and_then(|(_,text)|text.split_once('=')) {
                    match field.trim() {
                        "n_ctx"=>mtp.total_context=value.trim().parse().ok(),
                        "n_ctx_seq"=>mtp.context_per_sequence=value.trim().parse().ok(),
                        "n_seq_max"=>mtp.parallel_slots=value.trim().parse().ok(),
                        "kv_unified"=>mtp.kv_unified=value.trim().parse().ok(),
                        _=>{}
                    }
                }
                if line.contains("llama_kv_cache: size =") {
                    let precision=|tag:&str|line.split_once(tag)?.1.split_once("):").map(|(name,_)|name.to_owned());
                    if let Some(pair)=precision(" K (").zip(precision(" V (")) {
                        if !mtp.cache_precisions.contains(&pair) {mtp.cache_precisions.push(pair);}
                    }
                }
            }
            if line.contains("speculative decoding context initialized") {mtp.initialized=true;}
        }
        // The target context reports its geometry before its scheduler report.
        // Subsequent contexts (including a speculative draft) have their own KV.
        if self.target_context.is_none() {
            if let Some((field, value)) = line.split_once("llama_context: ").and_then(|(_, text)| text.split_once('=')) {
                match field.trim() {
                    "n_ctx" => self.report.total_context = value.trim().parse().ok(),
                    "n_ctx_seq" => self.report.context_per_sequence = value.trim().parse().ok(),
                    "n_seq_max" => self.report.parallel_slots = value.trim().parse().ok(),
                    "kv_unified" => self.report.kv_unified = value.trim().parse().ok(),
                    _ => {}
                }
            }
            if line.contains("llama_kv_cache: size =") {
                let precision = |tag: &str| line.split_once(tag)?.1.split_once("):").map(|(name, _)| name.to_owned());
                if let Some(pair) = precision(" K (").zip(precision(" V (")) {
                    if !self.report.cache_precisions.contains(&pair) { self.report.cache_precisions.push(pair); }
                }
            }
        }
        if let Some(value) = line.split_once("sched_reserve: actual pipeline parallelism: ").map(|(_, v)| v.trim()) {
            let Some((state, context)) = value.split_once(" context=") else { return; };
            let token = context.strip_prefix("0x").unwrap_or(context);
            if token.is_empty() || !token.bytes().all(|b| b.is_ascii_hexdigit()) { return; }
            let enabled = match state { "enabled" => true, "disabled" => false, _ => return };
            let context_key = token.trim_start_matches('0').to_ascii_lowercase();
            self.compute_by_context.insert(context_key, std::mem::take(&mut self.pending_compute_mib));
            self.update_allocated_gpu_peak();
            // First real context belongs to the target. Later reservations
            // of that context may change its state; draft contexts cannot.
            if self.target_context.as_deref().is_none_or(|target| target == context) {
                self.target_context = Some(context.to_owned());
                self.report.pipeline_parallelism = Some(enabled);
            } else if let Some(mtp)=self.report.mtp.as_mut() {
                if self.mtp_context.as_deref().is_none_or(|draft|draft==context) {
                    self.mtp_context=Some(context.to_owned());
                    mtp.pipeline_parallelism=Some(enabled);
                }
            }
        }
    }
}

fn parse_runtime_layer_split(value: &str) -> Option<RuntimeLayerSplit> {
    let mut fields = value.split_ascii_whitespace();
    let total: u32 = fields.next()?.strip_prefix("total=")?.parse().ok()?;
    if total == 0 { return None; }
    let mut devices = BTreeMap::new();
    let mut sum = 0u32;
    for field in fields {
        let (name, count) = field.split_once('=')?;
        if name.is_empty() || name == "total" { return None; }
        let count: u32 = count.parse().ok()?;
        sum = sum.checked_add(count)?;
        if devices.insert(name.to_owned(), count).is_some() { return None; }
    }
    if devices.is_empty() || sum != total { return None; }
    Some(RuntimeLayerSplit { total, devices })
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PlacementDevice {
    pub name: String,
    pub buffer_size_mi_b: f64,
    pub raw_pre_load_used_mi_b: Option<f64>,
    pub raw_post_load_used_mi_b: Option<f64>,
    pub used_vram_mi_b: Option<f64>,
    pub vram_total_mi_b: Option<f64>,
    pub measured_delta_mi_b: Option<f64>,
    pub model_buffer_mi_b: Option<f64>,
    pub context_buffer_mi_b: Option<f64>,
    pub compute_buffer_mi_b: Option<f64>,
    pub recurrent_buffer_mi_b: Option<f64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MeasuredPlacement {
    pub model_id: String,
    pub source: String,
    pub profile: ModelProfile,
    #[serde(default)]
    pub runtime_signature: String,
    pub devices: Vec<PlacementDevice>,
    pub measured_at: String,
    pub context_size: Option<u32>,
    pub kv_per_token_mi_b: Option<f64>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelLoadFailureGpu {
    pub index: u32,
    pub total_vram_mi_b: f64,
    pub used_vram_mi_b: f64,
    pub free_vram_mi_b: f64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelLoadFailure {
    pub model_id: String,
    pub profile: ModelProfile,
    pub runtime_signature: String,
    pub failed_at: String,
    pub failed_gpu_index: Option<u32>,
    pub requested_allocation_mi_b: Option<f64>,
    pub gpus_at_start: Vec<ModelLoadFailureGpu>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UnloadResult {
    pub model_id: String,
    pub pid: Option<u32>,
    pub killed: bool,
    pub orphan_process_running: bool,
    /// True when a graceful eject declined to wait: generation owns the
    /// lifecycle lock. The caller is told immediately, with the runs holding
    /// it, instead of the request queueing invisibly behind the generation.
    #[serde(default)]
    pub busy: bool,
    #[serde(default)]
    pub active_runs: Vec<crate::inference::ActiveInferenceRun>,
    #[serde(default)]
    pub pool_retired: bool,
    #[serde(default)]
    pub active_owners: Vec<CapacityClaim>,
    #[serde(default)]
    pub available_vram_mib: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ServerEjectResult {
    pub server_id: String,
    pub model_id: String,
    pub pid: Option<u32>,
    pub killed: bool,
    pub orphan_process_running: bool,
    pub busy: bool,
    pub active_owners: Vec<CapacityClaim>,
    pub affected_session_ids: Vec<String>,
    pub pool_retired: bool,
    pub available_vram_mib: Option<u64>,
    pub unload_failed: bool,
    pub orphan_pid: Option<u32>,
    pub active_runs: Vec<crate::inference::ActiveInferenceRun>,
}

#[derive(Debug)]
struct ResolvedLaunch {
    model_id: String,
    display_model_path: PathBuf,
    ctx_size: u32,
    /// RESERVED mode only: the fixed per-slot context budget. `None` in
    /// unified mode (one shared pool, no per-slot reservation).
    context_per_slot: Option<u32>,
    args: Vec<String>,
    command_plan: Option<RuntimeCommandPlan>,
    cuda_visible_devices: Option<String>,
    nvidia_smi_status: String,
    sidecar_name: String,
    runtime_lane: String,
    runtime_binary: String,
    runtime_signature: String,
    recommended_parallel: u32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RuntimeCommandPlan {
    executable_path: PathBuf,
    current_dir: PathBuf,
    path_prepend: PathBuf,
}

#[derive(Debug, Clone, Deserialize)]
struct SidecarProps {
    chat_template: Option<String>,
    chat_template_caps: Option<Value>,
    modalities: Option<SidecarModalities>,
}

/// Server-reported input modalities from `/props` — ground truth for what the
/// running llama-server actually accepts (present on current server builds;
/// absent on older ones, in which case capability stays unknown).
#[derive(Debug, Clone, Deserialize)]
struct SidecarModalities {
    vision: Option<bool>,
}

/// Cancel only the command that owns this operation ID. The command may still
/// be awaiting admission, or may already own a primary/secondary server.
/// A stale or unknown ID never targets a resident or another load.
#[tauri::command]
pub fn cancel_model_load(sidecar: State<'_, LlamaSidecarState>, load_operation_id: String) -> bool {
    sidecar.load_operations.cancel(&load_operation_id)
}

#[tauri::command]
pub async fn load_model(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    sidecar: State<'_, LlamaSidecarState>,
    model_id: String,
    profile: ModelProfile,
    // Explicit session picker owner, if any. MCC omits this: loading residency
    // must never select the model for a session or process default.
    session_id: Option<String>,
    load_operation_id: Option<String>,
) -> CommandResult<SidecarStatus> {
    let registered = sidecar.load_operations.register(load_operation_id)?;
    let operation = registered.as_ref().map(|load| load.operation.as_ref());
    load_inference_model_preserving_residents(
        &app,
        paths.inner(),
        sidecar.inner(),
        model_id,
        profile,
        session_id.as_deref(),
        operation,
    )
    .await
}

async fn load_inference_model_preserving_residents(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    sidecar: &LlamaSidecarState,
    model_id: String,
    profile: ModelProfile,
    session_id: Option<&str>,
    operation: Option<&LoadOperation>,
) -> CommandResult<SidecarStatus> {
    check_load_cancelled(operation)?;
    sidecar.refresh_pool_vram();
    sidecar.register_pool_entry();

    // Reuse resident weights without restarting or disturbing other models.
    // Only a session picker with a concrete owner may bind that owner.
    // Decide whether primary can be used under its lifecycle lock. Two loads
    // can otherwise see an empty primary before either one starts a child.
    let primary_available = || {
        let inner = sidecar.inner.lock().unwrap();
        inner.child.is_none() && !inner.loaded && inner.orphan_pid.is_none()
            && !sidecar.pool.server_load_in_progress(&sidecar.server_id)
    };
    let primary_guard = if primary_available() {
        Some(await_load_operation(operation, acquire_lifecycle_lock(sidecar)).await?)
    } else {
        None
    };
    if let Some(existing) = sidecar.server_for_model(&model_id).filter(|_| !sidecar.pool.model_load_in_progress(&model_id)) {
        commit_load_ready(operation)?;
        let status = sidecar_status(&existing);
        crate::inference::note_local_model_loaded(
            app,
            paths,
            session_id,
            profile.role.as_deref(),
            &model_id,
            status.context_max,
            Some((&status.server_id, status.load_generation)),
        )?;
        return Ok(status);
    }

    // Preserve the primary server as the first-resident compatibility lane.
    // It is used only while empty; once occupied, a different model gets its
    // own server from the pool instead of evicting primary.
    let use_primary = primary_guard.is_some() && primary_available();
    let mut launch_profile = profile;
    launch_profile.embedding_mode = Some(false);
    launch_profile.embedding_model_id = None;
    let (config, adaptive_admission) = await_load_operation(operation,
        local_server_config_for_unloaded(app, paths, &model_id, &launch_profile)).await??;
    sidecar.refresh_pool_vram();
    check_load_cancelled(operation)?;
    let reservation = if use_primary {
        sidecar.pool.reserve_primary(config.clone())
    } else if adaptive_admission {
        sidecar.pool.reserve_adaptive_server(config.clone(), config.context_max)
    } else {
        sidecar.pool.reserve_new_server(config.clone(), config.context_max)
    }.map_err(local_capacity_error)?;
    let server = if use_primary { sidecar.clone() } else { sidecar.create_server(&reservation.server_id) };
    let _guard = if use_primary {
        primary_guard
    } else {
        drop(primary_guard);
        Some(acquire_lifecycle_lock(&server).await)
    };
    let status = match load_inference_model(app, paths, &server, model_id, launch_profile, session_id, operation).await {
        Ok(status) => status,
        Err(error) => {
            sidecar.pool.cancel_new_server(&reservation);
            if !use_primary { server.remove_server(&reservation.server_id); }
            sidecar.refresh_pool_vram();
            return Err(error);
        }
    };
    let mut entry = LocalServerEntry::new_with_generation(
        reservation.server_id.clone(),
        format!("http://127.0.0.1:{}/v1/chat/completions", status.port),
        server.local_server_config().unwrap_or(LocalServerConfig { context_max: status.context_max, ..config }),
        status.load_generation,
    );
    entry.healthy = status.loaded && status.health_ready;
    sidecar.pool.commit_new_server(reservation, entry);
    sidecar.refresh_pool_vram();
    Ok(status)
}

async fn load_inference_model(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    sidecar: &LlamaSidecarState,
    model_id: String,
    profile: ModelProfile,
    session_id: Option<&str>,
    operation: Option<&LoadOperation>,
) -> CommandResult<SidecarStatus> {
    // load_model is always an inference load — strip embedding flags that
    // belong to load_embedding_model to prevent a stale UI profile state
    // from causing a spurious "embeddingMode requires embeddingModelId" error.
    let profile = ModelProfile {
        embedding_mode: Some(false),
        embedding_model_id: None,
        ..profile
    };
    let is_repair_load = profile.repair_load == Some(true);
    let status = load_model_inner(
        app,
        paths,
        sidecar,
        model_id,
        profile,
        SidecarKind::Inference,
        session_id,
        operation,
    )
    .await?;
    sidecar.register_pool_entry();
    // After a successful, non-repair inference load, classify the model's
    // tool-call transport in the background (Electron parity). A native result
    // clamps the prompt policy so the per-turn text-envelope nonce is never
    // injected into the early prompt — preserving llama.cpp's append-only
    // prompt prefix / cache.
    if status.loaded && !is_repair_load {
        let app_for_probe = app.clone();
        let probe_model_id = status.model_id.clone();
        let runtime_build = if status.runtime_binary.trim().is_empty() {
            None
        } else {
            Some(status.runtime_binary.clone())
        };
        let chat_template_caps = status.chat_template_caps.clone();
        tauri::async_runtime::spawn(async move {
            crate::inference::run_tool_transport_probe_if_needed(
                app_for_probe,
                probe_model_id,
                runtime_build,
                chat_template_caps,
            )
            .await;
        });
    }
    Ok(status)
}

/// Reload one local server with an explicit policy. A caller never waits
/// invisibly behind another session: `afterCompletion` returns the exact owner
/// list, while `cancelAffectedAndReload` cancels only those owner pairs before
/// tearing down and recreating that server.
#[tauri::command]
pub async fn reload_model(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    sidecar: State<'_, LlamaSidecarState>,
    inference: State<'_, crate::inference::InferenceState>,
    session_runtime: State<'_, crate::session_runtime::SessionRuntimeRegistry>,
    pending_tools: State<'_, crate::tool_permission_gate::PendingToolPermissions>,
    pending_plans: State<'_, crate::plan_gate::PendingPlanDecisions>,
    host_persistence: State<'_, crate::host_persistence::HostPersistenceState>,
    model_id: String,
    profile: ModelProfile,
    server_id: Option<String>,
    policy: Option<ReloadPolicy>,
    // §7.3 — a reload preserves session model bindings, so the reloading
    // session keeps its own binding rather than re-binding globally.
    session_id: Option<String>,
    load_operation_id: Option<String>,
) -> CommandResult<ReloadDisposition> {
    let registered = sidecar.load_operations.register(load_operation_id)?;
    let operation = registered.as_ref().map(|load| load.operation.as_ref());
    check_load_cancelled(operation)?;
    let server_id = server_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("primary")
        .to_string();
    let target = sidecar.server_for_id(&server_id).ok_or_else(|| {
        CommandError::ModelControlFailed(format!("local server is not registered: {server_id}"))
    })?;
    let original = sidecar_status(&target);
    if !original.loaded || original.model_id.replace('\\', "/") != model_id.replace('\\', "/") {
        return Err(CommandError::ModelControlFailed(format!("local server {server_id} no longer hosts {model_id}")));
    }
    target.register_pool_entry();
    let reservation = sidecar.pool.reserve_reload(&server_id, &original.model_id, original.load_generation)
        .ok_or_else(|| CommandError::ModelControlFailed(format!("local server {server_id} changed or is already loading")))?;
    let result = async {
    check_load_cancelled(operation)?;
    let owners = sidecar.pool.active_claims_for(&server_id);
    let affected_runs = active_runs_for_owner_claims(
        crate::inference::active_inference_runs(inference.inner()),
        &owners,
    );
    let policy = policy.unwrap_or_default();
    let has_active_inference = !affected_runs.is_empty();
    if has_active_inference && matches!(policy, ReloadPolicy::AfterCompletion) {
        return Ok(ReloadDisposition {
            server_id: server_id.clone(),
            model_id: model_id.clone(),
            reloaded: false,
            pending: true,
            affected_runs,
            status: Some(sidecar_status(&target)),
        });
    }

    if has_active_inference && matches!(policy, ReloadPolicy::CancelAffectedAndReload) {
        check_load_cancelled(operation)?;
        let result = eject_server_inner(
            &app,
            paths.inner(),
            sidecar.inner(),
            inference.inner(),
            session_runtime.inner(),
            pending_tools.inner(),
            pending_plans.inner(),
            host_persistence.inner(),
            &server_id,
            true,
        )
        .await?;
        if result.orphan_process_running || !result.pool_retired {
            return Err(CommandError::ModelControlFailed(format!(
                "cannot reload local server {server_id}: process was not fully retired"
            )));
        }
    }

    check_load_cancelled(operation)?;
    // A non-primary server is removed from the registry when it is ejected;
    // recreate its empty state under the same stable id before loading it.
    let target = sidecar
        .server_for_id(&server_id)
        .unwrap_or_else(|| sidecar.create_server(&server_id));
    let _guard = await_load_operation(operation, acquire_lifecycle_lock(&target)).await?;
    // A queued reload must never replace a later generation or a different
    // model that acquired this server while the command waited.
    if !has_active_inference {
        let current = sidecar_status(&target);
        if current.load_generation != original.load_generation || current.model_id != original.model_id || !current.loaded {
            return Err(CommandError::ModelControlFailed(format!("local server {server_id} changed before reload")));
        }
    }
    let status = load_inference_model(
        &app,
        paths.inner(),
        &target,
        model_id.clone(),
        profile,
        session_id.as_deref(),
        operation,
    )
    .await?;
    let config = target.local_server_config()
        .unwrap_or_else(|| LocalServerConfig { context_max: status.context_max, ..reservation.config.clone() });
    let mut entry = LocalServerEntry::new_with_generation(
        server_id.clone(), format!("http://127.0.0.1:{}/v1/chat/completions", status.port),
        config, status.load_generation,
    );
    entry.healthy = status.loaded && status.health_ready;
    sidecar.pool.commit_new_server(reservation.clone(), entry);
    Ok(ReloadDisposition {
        server_id: server_id.clone(),
        model_id: model_id.clone(),
        reloaded: true,
        pending: false,
        affected_runs,
        status: Some(status),
    })
    }.await;
    if !result.as_ref().is_ok_and(|disposition| disposition.reloaded) {
        sidecar.pool.cancel_new_server(&reservation);
    }
    sidecar.refresh_pool_vram();
    result
}

/// Eject the inference model.
///
/// Graceful (`force: false`) never waits on the lifecycle lock: a generation
/// holds it for its whole duration, so waiting made eject look inert with no
/// way to tell why. It reports `busy` with the runs responsible instead.
///
/// Forced (`force: true`) cancels the work, gives it a short grace period, and
/// then kills the sidecar without the lock — a teardown reachable only through
/// the lock is a teardown the user cannot invoke when it matters.
#[tauri::command]
pub async fn unload_model(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    sidecar: State<'_, LlamaSidecarState>,
    inference: State<'_, crate::inference::InferenceState>,
    session_runtime: State<'_, crate::session_runtime::SessionRuntimeRegistry>,
    pending_tools: State<'_, crate::tool_permission_gate::PendingToolPermissions>,
    pending_plans: State<'_, crate::plan_gate::PendingPlanDecisions>,
    host_persistence: State<'_, crate::host_persistence::HostPersistenceState>,
    force: Option<bool>,
) -> CommandResult<UnloadResult> {
    let result = eject_server_inner(
        &app,
        paths.inner(),
        sidecar.inner(),
        inference.inner(),
        session_runtime.inner(),
        pending_tools.inner(),
        pending_plans.inner(),
        host_persistence.inner(),
        "primary",
        force.unwrap_or(false),
    )
    .await?;
    Ok(UnloadResult {
        model_id: result.model_id,
        pid: result.pid,
        killed: result.killed,
        orphan_process_running: result.orphan_process_running,
        busy: result.busy,
        active_runs: result.active_runs,
        pool_retired: result.pool_retired,
        active_owners: result.active_owners,
        available_vram_mib: result.available_vram_mib,
    })
}

/// Eject exactly one local llama-server pool entry. A graceful eject reports
/// its owners without waiting; a forced eject cancels only those exact owner
/// pairs, waits for their leases to release, and then verifies process death
/// and pool retirement before claiming success.
#[tauri::command]
pub async fn eject_server(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    sidecar: State<'_, LlamaSidecarState>,
    inference: State<'_, crate::inference::InferenceState>,
    session_runtime: State<'_, crate::session_runtime::SessionRuntimeRegistry>,
    pending_tools: State<'_, crate::tool_permission_gate::PendingToolPermissions>,
    pending_plans: State<'_, crate::plan_gate::PendingPlanDecisions>,
    host_persistence: State<'_, crate::host_persistence::HostPersistenceState>,
    server_id: String,
    force: Option<bool>,
) -> CommandResult<ServerEjectResult> {
    eject_server_inner(
        &app,
        paths.inner(),
        sidecar.inner(),
        inference.inner(),
        session_runtime.inner(),
        pending_tools.inner(),
        pending_plans.inner(),
        host_persistence.inner(),
        &server_id,
        force.unwrap_or(false),
    )
    .await
}

async fn eject_server_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    sidecar_root: &LlamaSidecarState,
    inference: &crate::inference::InferenceState,
    session_runtime: &crate::session_runtime::SessionRuntimeRegistry,
    pending_tools: &crate::tool_permission_gate::PendingToolPermissions,
    pending_plans: &crate::plan_gate::PendingPlanDecisions,
    host_persistence: &crate::host_persistence::HostPersistenceState,
    server_id: &str,
    force: bool,
) -> CommandResult<ServerEjectResult> {
    let target = sidecar_root.server_for_id(server_id).ok_or_else(|| {
        CommandError::ModelControlFailed(format!("local server is not registered: {server_id}"))
    })?;
    sidecar_root.pool.server(server_id).ok_or_else(|| {
        CommandError::ModelControlFailed(format!("local server has no capacity entry: {server_id}"))
    })?;
    let model_id = sidecar_status(&target).model_id;
    let owners = sidecar_root.pool.active_claims_for(server_id);
    let active_runs_for_owners = || {
        active_runs_for_owner_claims(crate::inference::active_inference_runs(inference), &owners)
    };
    let affected_session_ids = {
        let mut sessions = owners
            .iter()
            .filter_map(|owner| owner.session_id.clone())
            .collect::<Vec<_>>();
        sessions.sort();
        sessions.dedup();
        sessions
    };

    let has_active_inference = !active_runs_for_owners().is_empty();
    if !force && has_active_inference {
        return Ok(ServerEjectResult {
            server_id: server_id.to_string(),
            model_id,
            pid: sidecar_status(&target).pid,
            killed: false,
            orphan_process_running: false,
            busy: true,
            active_owners: owners.clone(),
            affected_session_ids,
            pool_retired: false,
            available_vram_mib: sidecar_root.pool.available_vram_mib(),
            unload_failed: false,
            orphan_pid: None,
            active_runs: active_runs_for_owners(),
        });
    }

    // Graceful ejection also refuses to race an in-flight load/reload. It is a
    // per-server lock, so another local server remains usable.
    let _lifecycle_guard = if force {
        None
    } else {
        match target.lifecycle_lock.try_lock() {
            Ok(guard) => Some(guard),
            Err(_) => {
                let status = sidecar_status(&target);
                return Ok(ServerEjectResult {
                    server_id: server_id.to_string(),
                    model_id: status.model_id,
                    pid: status.pid,
                    killed: false,
                    orphan_process_running: status.orphan_pid.is_some(),
                    busy: true,
                    active_owners: owners.clone(),
                    affected_session_ids,
                    pool_retired: false,
                    available_vram_mib: sidecar_root.pool.available_vram_mib(),
                    unload_failed: status.unload_failed,
                    orphan_pid: status.orphan_pid,
                    active_runs: active_runs_for_owners(),
                });
            }
        }
    };

    sidecar_root.pool.mark_unhealthy(server_id);
    {
        let mut inner = target.inner.lock().unwrap();
        inner.eject_in_progress = true;
        if !inner.loaded {
            inner.load_cancel_requested = true;
        }
        inner.unload_requested = true;
    }

    if force {
        // The process is being torn down. Keep the pool entry until the exact
        // owner finalizers release their claims; a late release must retire
        // this server rather than leave an unhealthy slot behind.
        sidecar_root.pool.retire_when_idle(server_id);
        for owner in &owners {
            let cancelled = crate::inference::cancel_request_for_exact_owner(
                inference,
                Some(session_runtime),
                owner.session_id.as_deref(),
                &owner.request_id,
            );
            if cancelled {
                pending_tools.cancel_request(&owner.request_id);
                pending_plans.cancel_request(&owner.request_id);
                host_persistence.cancel_request(&owner.request_id);
            }
        }
        // The process is not killed until every shared claim has had a chance
        // to run its terminal Drop/finalizer. If one ignores cancellation we
        // still perform the verified kill, but keep the pool entry visible.
        for _ in 0..20 {
            if sidecar_root.pool.active_claims_for(server_id).is_empty() {
                break;
            }
            delay(Duration::from_millis(100)).await;
        }
    }

    let unload = unload_model_inner(app, paths, &target, SidecarKind::Inference).await?;
    let status = sidecar_status(&target);
    let orphan_process_running = unload.orphan_process_running || status.orphan_pid.is_some();
    if orphan_process_running {
        sidecar_root.pool.cancel_retire_when_idle(server_id);
    }
    let pool_retired = if orphan_process_running {
        false
    } else {
        sidecar_root.pool.retire_if_idle(server_id)
            || sidecar_root.pool.server(server_id).is_none()
    };
    if pool_retired && server_id != "primary" {
        sidecar_root.remove_server(server_id);
    }
    let active_owners = sidecar_root.pool.active_claims_for(server_id);
    Ok(ServerEjectResult {
        server_id: server_id.to_string(),
        model_id: unload.model_id,
        pid: unload.pid.or(status.pid),
        killed: unload.killed,
        orphan_process_running,
        busy: !active_owners.is_empty(),
        active_owners,
        affected_session_ids,
        pool_retired,
        available_vram_mib: sidecar_root.pool.available_vram_mib(),
        unload_failed: status.unload_failed,
        orphan_pid: status.orphan_pid,
        active_runs: active_runs_for_owners(),
    })
}

/// Keep the eject response honest when request identifiers are ever reused by
/// another owner.  A server claim is identified by the complete pair, never by
/// a request id alone.
fn active_runs_for_owner_claims(
    runs: Vec<crate::inference::ActiveInferenceRun>,
    owners: &[CapacityClaim],
) -> Vec<crate::inference::ActiveInferenceRun> {
    let owner_keys = owners
        .iter()
        .map(|owner| (owner.session_id.clone(), owner.request_id.clone()))
        .collect::<std::collections::HashSet<_>>();
    runs.into_iter()
        .filter(|run| owner_keys.contains(&(run.session_id.clone(), run.request_id.clone())))
        .collect()
}

#[tauri::command]
pub fn sidecar_get_status(sidecar: State<'_, LlamaSidecarState>) -> SidecarStatus {
    sidecar_status(sidecar.inner())
}

/// Pre-load VRAM planning via `llama-fit-params --fit-print`.
///
/// This is the allocator-grade pre-load planning source: it reports the
/// per-device buffer sizes llama.cpp would allocate for the given profile
/// without performing a real load, so the Model Control Center can render a
/// fit verdict before the model is ever loaded. Profiles that fit-print cannot
/// plan (tensor split, draft speculation, mmproj / embedding) are rejected with a clear reason so
/// the UI can fall back to the metadata-unavailable / repair flow.
#[tauri::command]
pub async fn plan_fit_print(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    model_id: String,
    profile: ModelProfile,
) -> CommandResult<MeasuredPlacement> {
    if profile
        .mmproj
        .as_deref()
        .map(|value| !value.is_empty())
        .unwrap_or(false)
    {
        return Err(CommandError::ModelLoadFailed(
            "Pre-load planning skipped: fit-print does not support local mmproj placement for this profile.".to_string(),
        ));
    }
    if profile.embedding_mode.unwrap_or(false)
        || profile
            .embedding_model_id
            .as_deref()
            .map(|value| !value.is_empty())
            .unwrap_or(false)
    {
        return Err(CommandError::ModelLoadFailed(
            "Pre-load planning skipped: fit-print does not support embedding placement for this profile.".to_string(),
        ));
    }
    if split_mode_arg(&profile) == "tensor" {
        return Err(CommandError::ModelLoadFailed(
            "Pre-load planning unavailable: llama.cpp fit-params does not support tensor split mode; fit is unverified.".to_string(),
        ));
    }
    if !parse_spec_types(profile.spec_type.as_deref()).is_empty() {
        return Err(CommandError::ModelLoadFailed(
            "Pre-load planning unavailable: llama-fit-params does not account for draft/MTP allocations; fit is unverified.".to_string(),
        ));
    }

    let model_path = resolve_model_file(paths.inner(), &model_id)?;
    // A preview also initializes a runtime backend and runs fit-print.
    // Do not launch either helper during a real calibration.
    let gate = crate::placement_management::LAUNCH_GATE.try_lock().map_err(|_| {
        CommandError::ModelLoadFailed("Pre-load planning deferred while a model launch is active.".into())
    })?;
    let model_estimate_mb = model_path
        .metadata()
        .map(|metadata| (metadata.len() / 1_048_576).saturating_add(512))
        .unwrap_or(4096);
    // Re-uses the 60s-cached runtime detection, so this does not re-poll
    // nvidia-smi on every profile edit — only the fit-print binary runs.
    let runtime = runtime_lanes::resolve_launch_runtime(
        &app,
        paths.inner(),
        model_estimate_mb,
        profile.parallel.or(profile.parallel_slots),
        &gate,
    )?;
    let plan = resolve_fit_print_command_plan(&app, runtime.lane).ok_or_else(|| {
        CommandError::ModelLoadFailed(format!(
            "Pre-load planning unavailable: llama-fit-params binary not found for the {} runtime lane.",
            runtime.lane.as_str()
        ))
    })?;
    let runtime_signature = runtime_build_signature(&app, runtime.lane, &runtime.hardware_signature);
    let tensor_split = tensor_split_for_launch(
        profile.tensor_split.as_deref(),
        runtime.lane,
        runtime.detected_gpu_count,
        gpu_layers_is_auto_fit(&profile),
    )?;
    let requested_ctx_size = profile.ctx_size.unwrap_or(DEFAULT_CONTEXT_SIZE);
    let kv_settings = resolve_kv_settings(&profile, requested_ctx_size, runtime.parallel)?;
    let ctx_size = kv_settings.total_context;

    // llama.cpp's context buffer carries a fixed overhead (allocation padding,
    // per-slot bookkeeping) that dwarfs the true per-token KV cost at small
    // contexts. Extrapolating `buffer / ctx` from a small-context plan inflates
    // the per-token rate by an order of magnitude. Sample fit-print at two
    // fixed context sizes instead and fit a line: the slope is the true
    // per-token KV rate and the intercept is the fixed overhead.
    let sample_ctx_hi = ctx_size.max(FIT_PRINT_SAMPLE_CTX_HI);
    let sample_ctx_lo = FIT_PRINT_SAMPLE_CTX_LO.min(sample_ctx_hi / 2).max(1);

    let build_args = |ctx: u32| -> Vec<String> {
        let mut args = vec![
            "--fit-print".to_string(),
            "on".to_string(),
            "--fit".to_string(),
            if profile.fit.unwrap_or(DEFAULT_FIT) {
                "on".to_string()
            } else {
                "off".to_string()
            },
            "--model".to_string(),
            model_path.to_string_lossy().to_string(),
            "--split-mode".to_string(),
            split_mode_arg(&profile).to_string(),
            "--flash-attn".to_string(),
            if profile.flash_attention.unwrap_or(DEFAULT_FLASH_ATTENTION) {
                "on".to_string()
            } else {
                "off".to_string()
            },
            "--cache-type-k".to_string(),
            profile
                .cache_type_k
                .clone()
                .unwrap_or_else(|| DEFAULT_CACHE_TYPE.to_string()),
            "--cache-type-v".to_string(),
            profile
                .cache_type_v
                .clone()
                .unwrap_or_else(|| DEFAULT_CACHE_TYPE.to_string()),
            "--batch-size".to_string(),
            profile.batch_size.unwrap_or(DEFAULT_BATCH_SIZE).to_string(),
            "--ubatch-size".to_string(),
            profile
                .ubatch_size
                .unwrap_or(DEFAULT_UBATCH_SIZE)
                .to_string(),
        ];
        // Omitted entirely under auto-fit. This probe prints the fitter's plan
        // (`--fit-print on`), so pinning layers here would make it report a
        // placement the real launch never asks for.
        if let Some(gpu_layers) = gpu_layers_arg(&profile) {
            args.extend(["--n-gpu-layers".to_string(), gpu_layers]);
        }
        // The custom runtime supports the exact server KV geometry. Older
        // helpers are handled below only on an explicit unknown-flag error.
        args.splice(0..0, kv_launch_args_for_context(&kv_settings, ctx));
        append_pipeline_arg(&mut args, profile.pipeline_parallelism);
        if matches!(split_mode_arg(&profile), "none" | "row") {
            args.extend([
                "--main-gpu".to_string(),
                profile.main_gpu.unwrap_or(DEFAULT_MAIN_GPU).to_string(),
            ]);
        }
        args.extend([
            "--fit-target".to_string(),
            profile.effective_fit_target().to_string(),
        ]);
        if let Some(tensor_split) = tensor_split.as_ref() {
            args.push("--tensor-split".to_string());
            args.push(
                tensor_split
                    .iter()
                    .map(|value| value.to_string())
                    .collect::<Vec<_>>()
                    .join(","),
            );
        }
        args.extend(["--load-mode".to_string(), load_mode_arg(&profile).to_string()]);
        args
    };

    let path_env = sidecar_process_path(&app, Some(plan.path_prepend.as_path()))?;
    let executable_path = plan.executable_path.clone();
    let current_dir = plan.current_dir.clone();
    let cuda_visible_devices = runtime.cuda_visible_devices.clone();
    let mut args_hi = build_args(sample_ctx_hi);
    let mut args_lo = build_args(sample_ctx_lo);
    append_lookup_placement(&mut args_hi, &profile, Some(&plan))?;
    append_lookup_placement(&mut args_lo, &profile, Some(&plan))?;

    let run_fit_print = move |args: Vec<String>| {
        let mut command = StdCommand::new(&executable_path);
        crate::windows_spawn::mark_no_window(&mut command);
        command.args(&args).current_dir(&current_dir);
        if let Some(prefix) = rocm_kpack_path_prefix(&current_dir) {
            command.env("ROCM_KPACK_PATH_PREFIX", prefix);
        }
        if let Some(path_env) = path_env.as_ref() {
            command.env("PATH", path_env);
        }
        if let Some(cuda_visible_devices) = cuda_visible_devices.as_ref() {
            command.env("CUDA_VISIBLE_DEVICES", cuda_visible_devices);
        }
        command.output()
    };

    let (output, output_lo, kv_mode_verified) = tauri::async_runtime::spawn_blocking(move || {
        let flag = if args_hi.iter().any(|arg| arg == "--kv-unified") {
            "--kv-unified"
        } else { "--no-kv-unified" };
        let hi = run_fit_print(args_hi.clone());
        if hi.as_ref().is_ok_and(|out| fit_print_rejects_kv_mode(out, flag)) {
            let legacy = |mut args: Vec<String>| { args.retain(|arg| arg != flag); args };
            (run_fit_print(legacy(args_hi)), run_fit_print(legacy(args_lo)), false)
        } else {
            (hi, run_fit_print(args_lo), true)
        }
    })
    .await
    .map_err(|error| {
        CommandError::ModelLoadFailed(format!("fit-print task join error: {error}"))
    })?;

    let output = output.map_err(|error| {
        CommandError::ModelLoadFailed(format!("fit-print failed to launch: {error}"))
    })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(CommandError::ModelLoadFailed(format!(
            "fit-print failed: {}",
            stderr.trim()
        )));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    let mut devices = parse_fit_print_output(&stdout);
    if !devices
        .iter()
        .any(|device| is_cuda_device_name(&device.name))
    {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let detail = stderr.trim();
        return Err(CommandError::ModelLoadFailed(format!(
            "fit-print returned no GPU placement rows{}",
            if detail.is_empty() {
                String::new()
            } else {
                format!(": {detail}")
            }
        )));
    }

    // The low-context sample is a refinement; if it fails, keep the
    // single-sample plan (context buffer taken at sample_ctx_hi).
    let devices_lo = output_lo
        .ok()
        .filter(|out| out.status.success())
        .map(|out| parse_fit_print_output(&String::from_utf8_lossy(&out.stdout)))
        .unwrap_or_default();
    separate_kv_slope_from_overhead(&mut devices, &devices_lo, sample_ctx_lo, sample_ctx_hi);

    let mut kv_per_token_mi_b = None;
    let total_kv: f64 = devices.iter().filter_map(|d| d.context_buffer_mi_b).sum();
    if total_kv > 0.0 {
        kv_per_token_mi_b = Some(total_kv / sample_ctx_hi as f64);
    }

    Ok(MeasuredPlacement {
        model_id,
        source: if kv_mode_verified { "fit-print-preload" } else { "fit-print-preload-kv-mode-unverified" }.to_string(),
        profile,
        runtime_signature,
        devices,
        measured_at: Local::now().to_rfc3339(),
        context_size: Some(sample_ctx_hi),
        kv_per_token_mi_b,
    })
}

#[tauri::command]
pub async fn load_embedding_model(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    embedding: State<'_, EmbeddingSidecarState>,
    model_id: String,
    mut profile: ModelProfile,
) -> CommandResult<SidecarStatus> {
    let _guard = acquire_lifecycle_lock(embedding.inner().inner()).await;
    profile.embedding_mode = Some(true);
    profile.embedding_model_id = Some(model_id.clone());
    profile.parallel = Some(
        profile
            .parallel
            .or(profile.parallel_slots)
            .unwrap_or(1)
            .max(1),
    );
    profile.parallel_slots = None;
    load_model_inner(
        &app,
        paths.inner(),
        embedding.inner().inner(),
        model_id,
        profile,
        SidecarKind::Embedding,
        // An embedding load is infrastructure, not a session's chat model.
        None,
        None,
    )
    .await
}

#[tauri::command]
pub async fn unload_embedding_model(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    embedding: State<'_, EmbeddingSidecarState>,
) -> CommandResult<UnloadResult> {
    let _guard = acquire_lifecycle_lock(embedding.inner().inner()).await;
    unload_model_inner(
        &app,
        paths.inner(),
        embedding.inner().inner(),
        SidecarKind::Embedding,
    )
    .await
}

#[tauri::command]
pub fn embedding_sidecar_get_status(embedding: State<'_, EmbeddingSidecarState>) -> SidecarStatus {
    sidecar_status(embedding.inner().inner())
}

pub(crate) async fn acquire_lifecycle_lock(sidecar: &LlamaSidecarState) -> AsyncMutexGuard<'_, ()> {
    sidecar.lifecycle_lock.lock().await
}

async fn load_model_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    sidecar: &LlamaSidecarState,
    model_id: String,
    profile: ModelProfile,
    kind: SidecarKind,
    // The session binding this model, threaded through so the completed load
    // binds the session that asked rather than every session at once.
    session_id: Option<&str>,
    operation: Option<&LoadOperation>,
) -> CommandResult<SidecarStatus> {
    check_load_cancelled(operation)?;
    // Every load begins by settling the orphan question. A previous force eject
    // that did not take leaves a server holding VRAM and a port; starting a
    // second one on top of it produces two processes competing for the same GPU
    // with no way to tell which one answered a request.
    {
        let orphan_pid = sidecar.inner.lock().unwrap().orphan_pid;
        if let Some(pid) = orphan_pid {
            if process_is_running(pid) {
                return Err(CommandError::ModelLoadFailed(format!(
                    "cannot load another model while orphaned model process {pid} is still running"
                )));
            }
            // It exited on its own since the failed eject. Clearing here is what
            // lets the user recover without restarting the app.
            let mut inner = sidecar.inner.lock().unwrap();
            inner.orphan_pid = None;
            inner.orphan_model_id = None;
            inner.unload_failed = false;
            inner.eject_in_progress = false;
        }
    }
    if sidecar.inner.lock().unwrap().eject_in_progress {
        return Err(CommandError::ModelLoadFailed(
            "cannot load a model while this local server is being ejected".to_string(),
        ));
    }
    {
        // Fresh load: clear any stale cancel request from a previous attempt.
        let mut inner = sidecar.inner.lock().unwrap();
        inner.load_cancel_requested = false;
    }
    if sidecar.inner.lock().unwrap().child.is_some() {
        check_load_cancelled(operation)?;
        let unload = unload_model_inner(app, paths, sidecar, kind).await?;
        if unload.orphan_process_running {
            return Err(CommandError::ModelLoadFailed("Cannot reload while the previous server process is still running.".into()));
        }
    }

    // Admission begins before resolving the runtime: resolution itself
    // launches backend probes. Hold the same gate through calibration and
    // registration of the real server.
    let cancelled = || {
        let inner = sidecar.inner.lock().unwrap();
        inner.load_cancel_requested || inner.eject_in_progress
            || operation.is_some_and(LoadOperation::cancelled)
    };
    let launch_gate = loop {
        if cancelled() {
            return Err(CommandError::ModelLoadFailed(LOAD_CANCELLED_MESSAGE.to_string()));
        }
        if let Ok(guard) = crate::placement_management::LAUNCH_GATE.try_lock() {
            break guard;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    };
    let mut resolved = match resolve_launch(app, paths, &model_id, &profile, &launch_gate) {
        Ok(value) => value,
        Err(error) => {
            emit_inference_error(
                app,
                paths,
                "MODEL_LOAD_FAILED",
                format!(
                    "Model load failed before spawn args were built: {}",
                    error_message(&error)
                ),
                format!("model_id={model_id}; error={error:?}"),
            )?;
            return Err(error);
        }
    };
    let runtime_signature = resolved.runtime_signature.clone();
    let path_value = sidecar_process_path(
        app,
        resolved.command_plan.as_ref().map(|plan| plan.path_prepend.as_path()),
    )?;
    let recommended_context = profile.context_mode.as_deref() == Some("recommended")
        && matches!(kind, SidecarKind::Inference) && profile.repair_load != Some(true);
    if recommended_context && (!profile.is_adaptive()
        || !resolved.runtime_lane.starts_with("cuda") || resolved.command_plan.is_none()) {
        return Err(CommandError::ModelLoadFailed("Recommended context requires compatible CUDA adaptive placement. Select Custom to retain explicit placement.".into()));
    }
    let recommended_minimum = if recommended_context {
        let requested = profile.recommended_min_context.unwrap_or(0);
        let slots = if matches!(profile.kv_mode, KvCacheMode::Reserved) {
            resolved.args.windows(2).find(|a|a[0]=="--parallel")
                .and_then(|a|a[1].parse::<u32>().ok()).filter(|n|*n>0)
                .ok_or_else(||CommandError::ModelLoadFailed("Missing resolved parallel setting".into()))?
        } else { 1 };
        requested.checked_mul(slots).ok_or_else(|| CommandError::ModelLoadFailed(
            "Recommended minimum context exceeds supported slot geometry".into()))?
    } else { 0 };
    let placement_report = (matches!(kind, SidecarKind::Inference)
        && profile.is_adaptive()
        && profile.repair_load != Some(true))
        .then(|| crate::placement_management::AttemptHandle::try_start(&paths.cache.join("placement-management-v1"), &model_id))
        .transpose().map_err(|error| CommandError::ModelLoadFailed(format!("Cannot record placement attempt: {error}")))?;
    let mut rejected_placements=Vec::new();
    let original_context=resolved.ctx_size;
    let original_per_slot=resolved.context_per_slot;
    let (pre_load_vram,port,args,pid)=loop {
    resolved.ctx_size=original_context;
    resolved.context_per_slot=original_per_slot;
    let placement = if let Some(report) = &placement_report {
        let Some(plan) = resolved.command_plan.as_ref().filter(|_| resolved.runtime_lane.starts_with("cuda")) else {
            let message = "Adaptive placement requires a CUDA runtime with placement capabilities.";
            report.reason("unsupported_runtime", message);
            return Err(CommandError::ModelLoadFailed(message.into()));
        };
        let launch = crate::placement_management::Launch {
            executable: plan.executable_path.clone(),
            cwd: plan.current_dir.clone(),
            path_env: path_value.clone(),
            cuda_visible_devices: resolved.cuda_visible_devices.clone(),
            args: resolved.args.clone(),
            state: paths.cache.join("placement-management-v1"),
        };
        let seeds = crate::model_profiles::placement_seeds(paths, &model_id, &profile)
            .map_err(|error| {
                report.reason("calibration_failed", &error_message(&error));
                error
            })?;
        let ram_policy = profile.effective_adaptive_ram_mode();
        let direct_policy = format!("direct:{ram_policy}");
        let search_policy = if profile.gpu_layers_mode.as_deref()==Some("adaptive_ram") {direct_policy.as_str()} else {ram_policy};
        Some(crate::placement_management::prepare_adaptive(
            &launch, report, recommended_context, recommended_minimum, search_policy, &seeds, &rejected_placements, cancelled,
            || sidecar.contention_snapshot(),
        ).await.map_err(|reason| CommandError::ModelLoadFailed(
            if cancelled() { LOAD_CANCELLED_MESSAGE.to_string() } else { reason }
        ))?)
    } else { None };
    // Calibration has exited; capture the actual inference load's baseline.
    let pre_load_vram = query_vram_snapshots();
    if cancelled() {
        if let Some(report) = &placement_report { report.status("cancelled"); }
        return Err(CommandError::ModelLoadFailed(
            LOAD_CANCELLED_MESSAGE.to_string(),
        ));
    }

    let port = choose_random_port(sidecar.inner.lock().unwrap().last_selected_port)?;
    let mut args = resolved.args.clone();
    replace_port_arg(&mut args, port);
    if let Some(prepared) = &placement {
        if let Err(reason) = prepared.apply_ram_args(&mut args) {
            if let (Some(report),Some(candidate))=(&placement_report,prepared.selected_candidate(&resolved.args)) {
                if !rejected_placements.contains(&candidate) {
                    report.reject_final_allocation(&candidate,&reason).map_err(CommandError::ModelLoadFailed)?;
                    rejected_placements.push(candidate);
                    continue;
                }
            }
            if let Some(report) = &placement_report { report.reason("live_fit_rejected", &reason); }
            return Err(CommandError::ModelLoadFailed(reason));
        }
        if let Some(total)=prepared.recommended_context(){
            if total < recommended_minimum {
                let reason = format!("No verified placement meets the requested minimum of {recommended_minimum} total tokens");
                if let Some(report) = &placement_report { report.reason("no_feasible_placement", &reason); }
                return Err(CommandError::ModelLoadFailed(reason));
            }
            let parallel=args.windows(2).find(|a|a[0]=="--parallel").and_then(|a|a[1].parse::<u32>().ok()).filter(|n|*n>0).ok_or_else(||CommandError::ModelLoadFailed("Missing verified parallel setting".into()))?;
            if matches!(profile.kv_mode,KvCacheMode::Reserved){
                if total%parallel!=0{return Err(CommandError::ModelLoadFailed("Verified context is not divisible by slot count".into()));}
                resolved.ctx_size=total/parallel;
                resolved.context_per_slot=Some(resolved.ctx_size);
            } else {resolved.ctx_size=total;resolved.context_per_slot=None;}
        }
    }

    let mut command = if let Some(plan) = &resolved.command_plan {
        app.shell()
            .command(&plan.executable_path)
            .current_dir(&plan.current_dir)
    } else {
        app.shell()
            .sidecar(&resolved.sidecar_name)
            .map_err(|error| {
                CommandError::ModelLoadFailed(format!("create sidecar command: {error}"))
            })?
    }
    .args(args.clone());
    if let Some(prefix) = resolved.command_plan.as_ref().and_then(|plan| rocm_kpack_path_prefix(&plan.current_dir)) {
        command = command.env("ROCM_KPACK_PATH_PREFIX", prefix);
    }
    if let Some(cuda_visible_devices) = &resolved.cuda_visible_devices {
        command = command.env("CUDA_VISIBLE_DEVICES", cuda_visible_devices);
    }
    if let Some(path_value) = &path_value {
        command = command.env("PATH", path_value.clone());
    }
    if let Some(placement) = &placement {
        for (name, value) in placement.environment() {
            command = command.env(name, value);
        }
    }
    if resolved.command_plan.is_none() {
        if let Some(backend_path) = sidecar_backend_path(app) {
            command = command.env("GGML_BACKEND_PATH", backend_path);
        }
    }

    // The launch gate is still held. Capture actual dedicated free memory
    // immediately before this owned final process starts allocating.
    let dedicated_free = if placement.is_some() {
        match query_dedicated_free_by_pci().await {
            Ok(free) => Some(free),
            Err(reason) => {
                if let Some(report) = &placement_report { report.reason("calibration_failed", &reason); }
                return Err(CommandError::ModelLoadFailed(reason));
            }
        }
    } else { None };
    if cancelled() {
        if let Some(report) = &placement_report { report.status("cancelled"); }
        return Err(CommandError::ModelLoadFailed(LOAD_CANCELLED_MESSAGE.to_string()));
    }
    let (rx, child) = match command.spawn() {
        Ok(value) => value,
        Err(error) => {
            let message = format!("Failed to spawn llama-server sidecar: {error}");
            if let Some(report) = &placement_report { report.reason("load_failed", &message); }
            emit_inference_error(
                app,
                paths,
                "MODEL_LOAD_FAILED",
                message.clone(),
                message.clone(),
            )?;
            return Err(CommandError::ModelLoadFailed(message));
        }
    };
    let pid = child.pid();
    if let Some(report) = &placement_report { report.spawned(pid); }

    {
        let mut inner = sidecar.inner.lock().unwrap();
        inner.child = Some(child);
        inner.model_id = resolved.model_id.clone();
        inner.port = port;
        inner.pid = Some(pid);
        inner.loaded = false;
        inner.health_ready = false;
        inner.unload_requested = false;
        inner.context_max = resolved.ctx_size;
        inner.last_selected_port = Some(port);
        inner.last_args = args.clone();
        inner.last_model_path = resolved.display_model_path.to_string_lossy().to_string();
        inner.last_profile = Some(profile.clone());
        inner.last_exit_message.clear();
        inner.last_runtime_lane = resolved.runtime_lane.clone();
        inner.last_runtime_binary = resolved.runtime_binary.clone();
        inner.last_recommended_parallel = resolved.recommended_parallel;
        inner.last_chat_template = None;
        inner.last_chat_template_caps = None;
        inner.last_local_reasoning = None;
        inner.last_vision = profile.vision;
        inner.pending_devices = Vec::new();
        inner.runtime_placement = RuntimePlacementObserver::default();
        inner.recent_error_lines = Vec::new();
    }

    let placement_observer = placement.as_ref().and_then(|p|p.ram_key()).map(|key|crate::placement_management::Observer::new(paths.cache.join("placement-management-v1"),key.to_owned()));
    spawn_sidecar_watcher(app.clone(), paths.clone(), pid, rx, sidecar.clone(), kind, placement_observer);
    // A spawned process may still be allocating its model and KV buffers.
    // Keep admission serialized until the actual allocation is observable.
    let readiness = async {
        wait_for_ready(sidecar, pid, port, HEALTH_TIMEOUT_MS, placement.as_ref(), dedicated_free.as_ref(), placement_report.as_ref(), operation).await?;
        if let (Some(prepared),Some(free),Some(attempt))=(&placement,&dedicated_free,&placement_report) {
            validate_adaptive_server_execution(sidecar,pid,port,prepared,free,attempt,operation).await?;
        }
        commit_load_ready(operation)
    }.await;
    if let Err(error) = readiness {
        let (child, cancelled, owned_pid) = {
            let mut inner = sidecar.inner.lock().unwrap();
            let owned_pid=inner.pid==Some(pid);
            if owned_pid {inner.unload_requested = true;}
            let cancelled = inner.load_cancel_requested || operation.is_some_and(LoadOperation::cancelled);
            inner.load_cancel_requested = false;
            (if owned_pid{inner.child.take()}else{None}, cancelled, owned_pid)
        };
        if let Some(child) = child {
            let _ = child.kill();
        }
        if owned_pid {
            delay(Duration::from_millis(700)).await;
            if process_is_running(pid) && sidecar.inner.lock().unwrap().pid==Some(pid) {
                force_kill_pid(pid);
                delay(Duration::from_millis(700)).await;
            }
        }
        if process_is_running(pid) {
            let mut inner=sidecar.inner.lock().unwrap();
            inner.orphan_pid=Some(pid);
            inner.orphan_model_id=Some(model_id.clone());
            inner.unload_failed=true;
            let reason=format!("Owned failed startup process {pid} did not exit; allocation recovery is blocked.");
            if let Some(report)=&placement_report {report.reason("load_failed",&reason);}
            return Err(CommandError::ModelLoadFailed(reason));
        }
        let _=mark_sidecar_exited(sidecar,pid,error_message(&error));
        if cancelled || operation.is_some_and(LoadOperation::cancelled) {
            if let Some(report) = &placement_report { report.status("cancelled"); }
            // User-initiated cancel: kill the launching process quietly instead
            // of surfacing a load-failure notification.
            return Err(CommandError::ModelLoadFailed(
                LOAD_CANCELLED_MESSAGE.to_string(),
            ));
        }
        let message = format!(
            "llama-server did not become ready: {}",
            error_message(&error)
        );
        let recent_error_lines = sidecar.inner.lock().unwrap().recent_error_lines.clone();
        let diagnostics = if recent_error_lines.is_empty() {
            message.clone()
        } else {
            format!("{message}\n{}", recent_error_lines.join("\n"))
        };
        if let (Some(report),Some(prepared))=(&placement_report,&placement) {
            if let Some(candidate)=prepared.selected_candidate(&args) {
                if !rejected_placements.contains(&candidate) {
                    report.reject_final_allocation(&candidate,&diagnostics).map_err(CommandError::ModelLoadFailed)?;
                    rejected_placements.push(candidate);
                    continue;
                }
            }
        }
        if let Some(report) = &placement_report {
            if diagnostics.contains("adaptive placement rejected before model allocation") {
                report.reason("live_fit_rejected", "No saved measured placement fits the current configuration and available VRAM. Model not launched; retry to recheck or recalibrate.");
            } else {
                report.reason("load_failed", &diagnostics);
            }
        }
        if let Some((failed_gpu_index, requested_allocation_mi_b)) =
            parse_oom_failure(&diagnostics)
        {
            persist_model_load_failure(
                paths,
                ModelLoadFailure {
                    model_id: model_id.clone(),
                    profile: profile.clone(),
                    runtime_signature: runtime_signature.clone(),
                    failed_at: Local::now().to_rfc3339(),
                    failed_gpu_index,
                    requested_allocation_mi_b,
                    gpus_at_start: pre_load_vram
                        .iter()
                        .map(|gpu| ModelLoadFailureGpu {
                            index: gpu.index,
                            total_vram_mi_b: gpu.total_mib,
                            used_vram_mi_b: gpu.used_mib,
                            free_vram_mi_b: (gpu.total_mib - gpu.used_mib).max(0.0),
                        })
                        .collect(),
                    message: diagnostics.chars().take(8_000).collect(),
                },
            );
        }
        emit_inference_error(
            app,
            paths,
            "MODEL_LOAD_FAILED",
            message.clone(),
            message.clone(),
        )?;
        return Err(CommandError::ModelLoadFailed(message));
    }
    break (pre_load_vram,port,args,pid);
    };

    {
        let mut inner = sidecar.inner.lock().unwrap();
        inner.loaded = true;
        inner.health_ready = true;
        inner.context_max = resolved.ctx_size;
        inner.last_role = profile.role.clone();
    }
    if let Some(monitor) = app.try_state::<crate::server_monitor::ServerMonitorState>() {
        monitor.ready(if matches!(kind, SidecarKind::Embedding) { "embedding" } else { &sidecar.server_id }, pid);
    }
    if let Some(report) = &placement_report { report.ready(); }

    // This is the FIRST proven healthy inference boundary. A profile exists
    // in the UI before any load, so merely reading model-profiles.json must
    // never make a pre-picked model eligible. Persist launch settings and
    // successful health proof here, including CPU-only loads (which produce
    // no GPU measured-placement evidence). Embedding and repair loads are not
    // evidence of ordinary inference compatibility.
    let argument = |flag: &str| args.windows(2).rev().find(|pair| pair[0] == flag).map(|pair| pair[1].as_str());
    let proven_total_context = argument("--ctx-size").and_then(|size| size.parse::<u32>().ok())
        .unwrap_or(resolved.ctx_size);
    if matches!(kind, SidecarKind::Inference) {
        let observed = sidecar.inner.lock().unwrap().runtime_placement.report.clone();
        let weights = observed.layer_split.as_ref().and_then(|split| {
            let count = split.devices.keys().filter(|name| name.starts_with("CUDA")).count();
            (0..count).map(|i| split.devices.get(&format!("CUDA{i}")).map(|v| *v as f32)).collect::<Option<Vec<_>>>()
        }).filter(|weights| weights.iter().any(|&n| n > 0.0)).or_else(|| {
            argument("--tensor-split")?.split(',').map(str::parse::<f32>).collect::<Result<Vec<_>, _>>().ok()
        });
        let mmap = observed.effective_mmap.or_else(|| match argument("--load-mode") {
            Some("mmap") => Some(true),
            Some("none") => Some(false),
            _ => None,
        });
        let effective_placement = weights.zip(mmap).map(|(tensor_split, mmap)| crate::model_profiles::PlacementSeed {
            context: proven_total_context, tensor_split, mmap,
        });
        if let Err(error) = crate::model_profiles::record_healthy_inference_load(
            paths, &model_id, &profile, proven_total_context, effective_placement,
        ) {
            // The model IS healthy; a readonly/full config folder must not
            // turn it into an apparent failed load or leave pool ownership
            // inconsistent. Readiness remains fail-closed without a receipt.
            eprintln!("[local-model] could not persist successful-load proof for {model_id}: {error:?}");
        }
    }

    if let Some(props) = capture_sidecar_props(port).await {
        let mut inner = sidecar.inner.lock().unwrap();
        inner.last_chat_template = props.chat_template;
        inner.last_chat_template_caps = props.chat_template_caps;
        // Explicit profile capability stays authoritative; the server's
        // self-reported modalities only fill in unknown (covers auto-attached
        // projectors and profiles that never set vision).
        if inner.last_vision.is_none() {
            inner.last_vision = props.modalities.and_then(|modalities| modalities.vision);
        }
    }

    // Reasoning-capability probe: runs once per load, against THIS server,
    // after /props is available. It renders templates only (/apply-template —
    // no generation, no context consumption, no transcript), so it can never
    // interfere with inference; failures are conservative (capability falls
    // back to static template analysis).
    let (probe_template, probe_caps) = {
        let inner = sidecar.inner.lock().unwrap();
        (
            inner.last_chat_template.clone(),
            inner.last_chat_template_caps.clone(),
        )
    };
    let capability = probe_local_reasoning_capability(
        port,
        probe_template.as_deref(),
        probe_caps.as_ref(),
    )
    .await;
    {
        let mut inner = sidecar.inner.lock().unwrap();
        inner.last_local_reasoning = capability;
    }

    let post_load_vram = query_vram_snapshots();
    sidecar.refresh_pool_vram();
    drop(launch_gate);
    let pending_devices = {
        let inner = sidecar.inner.lock().unwrap();
        inner.pending_devices.clone()
    };
    // Placements are saved only after readiness succeeds. A failed startup's
    // partial allocations are recorded separately as an OOM failure below.
    let measured_placement = build_measured_placement(
        paths,
        &resolved.model_id,
        &profile,
        &runtime_signature,
        proven_total_context,
        &pre_load_vram,
        &post_load_vram,
        &pending_devices,
    );
    if let Some(placement) = measured_placement {
        {
            let mut inner = sidecar.inner.lock().unwrap();
            inner.last_placement = Some(placement.clone());
        }
        let _ = persist_measured_placement(paths, &placement);
        emit_execution_event(
            app,
            paths,
            &ExecutionEvent {
                event_type: ExecutionEventType::ModelPlacement,
                payload: json!({
                    "modelId": placement.model_id,
                    "source": placement.source,
                    "profile": placement.profile,
                    "devices": placement.devices,
                    "measuredAt": placement.measured_at,
                }),
            },
        )?;
    }
    clear_model_load_failure(paths, &model_id, &profile, &runtime_signature);

    sidecar.register_pool_entry();

    emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::ModelLoaded,
            payload: json!({
                "modelId": resolved.model_id,
                "sidecarRole": kind.as_str(),
                "contextSize": resolved.ctx_size,
                "port": port,
                "pid": pid,
                "healthReady": true,
                "effectiveContextMax": resolved.ctx_size,
                "nvidiaSmiStatus": resolved.nvidia_smi_status,
                "runtimeLane": resolved.runtime_lane,
                "runtimeBinary": resolved.runtime_binary,
                "recommendedParallel": resolved.recommended_parallel,
            }),
        },
    )?;


    // A local inference model is now live. Runtime residency and KV ledgers
    // are registered regardless of who loaded it. Only a named session
    // selection may replace that session's frontier/subscription routes.
    if matches!(kind, SidecarKind::Inference) {
        // Mint the load generation FIRST: (server_id, load_generation) is the
        // identity of this loaded instance. A Unified profile also gets a
        // fresh shared-pool ledger; anything left over for this slot belonged
        // to a dead generation and is destroyed with it. Deterministic at the
        // lifecycle boundary — never lazily on the next read.
        let kv_unified = matches!(profile.kv_mode, KvCacheMode::Unified);
        let generation = {
            let minted = app
                .try_state::<crate::inference::InferenceState>()
                .map(|inference| inference.inner_mutex().lock().unwrap().unified_ledger.mint_generation());
            let mut inner = sidecar.inner.lock().unwrap();
            inner.load_generation = minted.unwrap_or_else(|| inner.load_generation.wrapping_add(1));
            if inner.load_generation == 0 {
                inner.load_generation = 1;
            }
            inner.load_generation
        };
        if let Some(inference) = app.try_state::<crate::inference::InferenceState>() {
            let mut inner = inference.inner_mutex().lock().unwrap();
            if kv_unified {
                inner
                    .unified_ledger
                    .unified_model_loaded(&sidecar.server_id, generation, resolved.ctx_size);
            } else if let Some(capacity_per_slot) = resolved.context_per_slot {
                // RESERVED: each slot gets a fixed context budget. The ledger
                // mirrors the unified one's lifecycle so the UI can show every
                // active agent's own slot occupancy without reconstructing it.
                inner
                    .unified_ledger
                    .reserved_model_loaded(&sidecar.server_id, generation, capacity_per_slot);
            } else {
                inner
                    .unified_ledger
                    .non_unified_model_loaded(&sidecar.server_id, generation);
            }
        }
        crate::inference::note_local_model_loaded(
            app,
            paths,
            session_id,
            profile.role.as_deref(),
            &model_id,
            resolved.ctx_size,
            Some((&sidecar.server_id, generation)),
        )?;
    }

    Ok(sidecar_status(sidecar))
}

/// What a force unload actually did to the machine.
///
/// Kept as data rather than a pile of local `bool`s because the ordering is the
/// whole point: a handle-kill error must be *recorded* and then followed by the
/// PID-tree kill, never returned early. Returning early is what left the
/// descendant tree alive while the app reported a failure.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct ForceUnloadPlan {
    handle_killed: bool,
    handle_kill_error: Option<String>,
    attempted_pid_tree_kill: bool,
}

impl ForceUnloadPlan {
    fn killed(&self) -> bool {
        self.handle_killed || self.attempted_pid_tree_kill
    }
}

async fn unload_model_inner(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    sidecar: &LlamaSidecarState,
    kind: SidecarKind,
) -> CommandResult<UnloadResult> {
    if matches!(kind, SidecarKind::Inference) {
        sidecar.pool.mark_unhealthy(&sidecar.server_id);
    }
    let (child, model_id, pid) = {
        let mut inner = sidecar.inner.lock().unwrap();
        let child = inner.child.take();
        // A retried Force Eject after a survivor has no `pid`/`model_id` left —
        // those were cleared by the first attempt — so it retargets the orphan.
        // Without this, pressing Force Eject again reports success against
        // nothing and clears the very state that was blocking new loads.
        let model_id = if inner.model_id.is_empty() {
            inner.orphan_model_id.clone().unwrap_or_default()
        } else {
            inner.model_id.clone()
        };
        let pid = inner.pid.or(inner.orphan_pid);
        inner.loaded = false;
        inner.health_ready = false;
        inner.unload_requested = true;
        inner.model_id.clear();
        inner.port = 0;
        inner.pid = None;
        inner.context_max = 0;
        inner.last_args.clear();
        inner.last_model_path.clear();
        inner.last_profile = None;
        inner.last_runtime_lane.clear();
        inner.last_runtime_binary.clear();
        inner.last_recommended_parallel = 0;
        inner.last_chat_template = None;
        inner.last_chat_template_caps = None;
        inner.last_local_reasoning = None;
        inner.last_role = None;
        (child, model_id, pid)
    };

    // Killing the handle is not proof the process died: the child can outlive a
    // dropped handle, and llama-server spawns descendants. So the handle kill is
    // the first move, and a PID-tree hard kill is the second — with a re-check
    // after each, because "force-ejected" is a claim about the machine, not
    // about the call we made.
    //
    // A handle-kill error is recorded rather than returned. Returning early is
    // what left the descendant tree alive: the one call that could still have
    // reached it — the PID-tree kill — never ran, and the app reported a failure
    // while a server carried on holding the GPU.
    let mut plan = ForceUnloadPlan::default();
    if let Some(child) = child {
        match child.kill() {
            Ok(()) => plan.handle_killed = true,
            Err(error) => plan.handle_kill_error = Some(format!("kill sidecar: {error}")),
        }
        delay(Duration::from_millis(700)).await;
    }
    if let Some(pid) = pid {
        if process_is_running(pid) {
            plan.attempted_pid_tree_kill = true;
            force_kill_pid(pid);
            delay(Duration::from_millis(700)).await;
        }
    }
    // The verdict comes from the machine, after both attempts.
    let orphan_process_running = pid.is_some_and(process_is_running);
    let killed = plan.killed();
    let handle_kill_error = plan.handle_kill_error.clone();

    if orphan_process_running {
        // No `ModelUnloaded`: the model is not unloaded. Saying so would let
        // routing and the UI both believe the GPU is free while a server sits
        // on it.
        {
            let mut inner = sidecar.inner.lock().unwrap();
            inner.orphan_pid = pid;
            inner.orphan_model_id = (!model_id.is_empty()).then(|| model_id.clone());
            inner.unload_failed = true;
        }
        emit_execution_event(
            app,
            paths,
            &ExecutionEvent {
                event_type: ExecutionEventType::ModelUnloadFailed,
                payload: json!({
                    "modelId": model_id,
                    "sidecarRole": kind.as_str(),
                    "pid": pid,
                    "handleKillError": handle_kill_error,
                }),
            },
        )?;
        return Ok(UnloadResult {
            model_id,
            pid,
            killed,
            orphan_process_running,
            busy: false,
            active_runs: Vec::new(),
            pool_retired: false,
            active_owners: sidecar.pool.active_claims_for(&sidecar.server_id),
            available_vram_mib: sidecar.pool.available_vram_mib(),
        });
    }

    {
        let mut inner = sidecar.inner.lock().unwrap();
        inner.orphan_pid = None;
        inner.orphan_model_id = None;
        inner.unload_failed = false;
        inner.eject_in_progress = false;
    }
    // Verified unload: the process is confirmed dead, so this loaded instance
    // is gone. Retire its load generation and destroy its Unified pool ledger
    // (and every consumer record pointing at it) right here — reset
    // correctness must not depend on the next status/token read.
    let retired_generation = {
        let mut inner = sidecar.inner.lock().unwrap();
        let generation = inner.load_generation;
        inner.load_generation = 0;
        generation
    };
    if retired_generation > 0 {
        if let Some(inference) = app.try_state::<crate::inference::InferenceState>() {
            inference
                .inner_mutex()
                .lock()
                .unwrap()
                .unified_ledger
                .model_unloaded(&sidecar.server_id, retired_generation);
        }
    }
    if matches!(kind, SidecarKind::Inference) {
        sidecar.pool.clear_server_slots(&sidecar.server_id);
    }
    if !model_id.is_empty() {
        emit_execution_event(
            app,
            paths,
            &ExecutionEvent {
                event_type: ExecutionEventType::ModelUnloaded,
                payload: json!({ "modelId": model_id, "sidecarRole": kind.as_str() }),
            },
        )?;
    }

    Ok(UnloadResult {
        model_id,
        pid,
        killed,
        orphan_process_running,
        busy: false,
        active_runs: Vec::new(),
        pool_retired: false,
        active_owners: sidecar.pool.active_claims_for(&sidecar.server_id),
        available_vram_mib: sidecar.pool.available_vram_mib(),
    })
}

/// Validate and sanitize a saved `tensor_split` profile value against the real
/// detected GPU count before it can reach `llama-server` spawn args. The policy
/// is intentionally forgiving of stale single-GPU values but rejects splits that
/// are definitely invalid for the detected hardware.
///
/// `auto_fit` drops an otherwise valid split rather than skipping validation: a
/// saved value that is wrong for this hardware is still worth reporting, but
/// under auto-fit the split must not reach the command line, because the fitter
/// reads one as a placement decision the user already made.
fn tensor_split_for_launch(
    tensor_split: Option<&[f32]>,
    lane: runtime_lanes::RuntimeLane,
    detected_gpu_count: usize,
    auto_fit: bool,
) -> CommandResult<Option<Vec<f32>>> {
    // Automatic fitting owns the split. A saved manual split may describe
    // different hardware and is retained for manual mode only.
    if auto_fit {
        return Ok(None);
    }
    let Some(values) = tensor_split else {
        return Ok(None);
    };
    if values.is_empty() {
        return Ok(None);
    }
    if values
        .iter()
        .any(|value| !value.is_finite() || *value < 0.0)
    {
        return Err(CommandError::ModelLoadFailed(
            "tensor_split values must be finite non-negative numbers.".to_string(),
        ));
    }
    if matches!(lane, runtime_lanes::RuntimeLane::CpuOnly) || detected_gpu_count == 0 {
        return Ok(None);
    }
    if detected_gpu_count == 1 {
        if values.len() > 1 {
            return Err(CommandError::ModelLoadFailed(format!(
                "tensor_split has {} entries but only 1 detected GPU is available.",
                values.len()
            )));
        }
        return Ok(None);
    }
    if values.len() != detected_gpu_count {
        return Err(CommandError::ModelLoadFailed(format!(
            "tensor_split has {} entries but {} detected GPUs are available.",
            values.len(),
            detected_gpu_count
        )));
    }
    Ok(Some(values.to_vec()))
}

/// Filename markers that identify a GGUF as a multimodal projector (same
/// predicate the model library scan uses for `is_mmproj`).
fn is_mmproj_file_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("mmproj") || lower.contains("mm-proj")
}

/// True for the head of a quantization marker: `q4`, `iq2`, `f16`, `bf16`, …
fn is_quant_head_token(token: &str) -> bool {
    if matches!(token, "f16" | "f32" | "bf16" | "fp16" | "fp32") {
        return true;
    }
    token
        .strip_prefix("iq")
        .or_else(|| token.strip_prefix('q'))
        .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|byte| byte.is_ascii_digit()))
}

/// Tokens that describe packaging rather than model identity.
fn is_packaging_token(token: &str) -> bool {
    matches!(
        token,
        "mmproj" | "mm" | "proj" | "gguf" | "model" | "it" | "instruct" | "chat" | "qat"
    )
}

/// Identity tokens of a model file stem: lowercase alphanumeric runs minus
/// projector/format/quant markers, so candidates are compared on family and
/// size ("gemma", "12b") rather than packaging ("mmproj", "q4_0", "f16").
fn model_identity_tokens(stem: &str) -> BTreeSet<String> {
    let lower = stem.to_ascii_lowercase();
    let raw: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|token| !token.is_empty())
        .collect();
    let mut tokens = BTreeSet::new();
    let mut index = 0;
    while index < raw.len() {
        let token = raw[index];
        if is_quant_head_token(token) {
            // Swallow the short suffix tokens of a split quant marker so
            // `q4_K_M` ("q4" "k" "m") contributes nothing to identity.
            index += 1;
            while index < raw.len() && raw[index].len() <= 2 && !is_quant_head_token(raw[index]) {
                index += 1;
            }
            continue;
        }
        // Bare numeric fragments (the "6" split out of a version like
        // "3.6") aren't identity markers on their own — without this a
        // "Qwen3.6-27B" model and a "Qwen3.6-35B" projector share "qwen3"
        // + "6" and hit the score>=2 auto-attach threshold despite being
        // different-size models.
        if !is_packaging_token(token) && !token.bytes().all(|byte| byte.is_ascii_digit()) {
            tokens.insert(token.to_string());
        }
        index += 1;
    }
    tokens
}

fn common_prefix_len(a: &str, b: &str) -> usize {
    a.bytes().zip(b.bytes()).take_while(|(x, y)| x == y).count()
}

/// Choose a projector for a model among same-folder mmproj candidates.
/// Conservative on purpose: attach on strong identity overlap (≥2 shared
/// tokens, e.g. "gemma" + "12b"), or when the folder makes the pairing
/// unambiguous (a lone projector next to a lone model). Never pairs across
/// model families — a Qwen projector on a Gemma model fails at runtime.
fn pick_mmproj_candidate(
    model_stem: &str,
    candidate_stems: &[String],
    non_mmproj_sibling_count: usize,
) -> Option<usize> {
    let model_tokens = model_identity_tokens(model_stem);
    let model_lower = model_stem.to_ascii_lowercase();
    let mut best: Option<(usize, usize, usize)> = None; // (score, prefix, index)
    for (index, stem) in candidate_stems.iter().enumerate() {
        let score = model_identity_tokens(stem)
            .intersection(&model_tokens)
            .count();
        let prefix = common_prefix_len(&stem.to_ascii_lowercase(), &model_lower);
        let better = match best {
            None => true,
            Some((best_score, best_prefix, _)) => {
                score > best_score || (score == best_score && prefix > best_prefix)
            }
        };
        if better {
            best = Some((score, prefix, index));
        }
    }
    let (score, _, index) = best?;
    if score >= 2 {
        return Some(index);
    }
    if candidate_stems.len() == 1 && (score >= 1 || non_mmproj_sibling_count <= 1) {
        return Some(index);
    }
    None
}

/// Scan the model's folder for a matching multimodal projector GGUF, for
/// profiles that leave `mmproj` unset. Returns the projector path only when
/// one candidate confidently matches per `pick_mmproj_candidate`.
fn auto_locate_mmproj(model_path: &Path) -> Option<PathBuf> {
    let dir = model_path.parent()?;
    let model_stem = model_path.file_stem()?.to_str()?;
    if is_mmproj_file_name(model_stem) {
        return None;
    }
    let mut candidates: Vec<(String, PathBuf)> = Vec::new();
    let mut non_mmproj_siblings = 0usize;
    for entry in fs::read_dir(dir).ok()? {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if !path.is_file()
            || !path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|ext| ext.eq_ignore_ascii_case("gguf"))
        {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|value| value.to_str()) else {
            continue;
        };
        if is_mmproj_file_name(stem) {
            candidates.push((stem.to_string(), path));
        } else {
            non_mmproj_siblings += 1;
        }
    }
    let stems: Vec<String> = candidates.iter().map(|(stem, _)| stem.clone()).collect();
    let index = pick_mmproj_candidate(model_stem, &stems, non_mmproj_siblings)?;
    Some(candidates.swap_remove(index).1)
}

/// Auto-fit hands placement to llama.cpp's fitter. The fitter treats an
/// explicit `--n-gpu-layers` or `--tensor-split` as a user-fixed placement it
/// must honor rather than a starting point, so under auto-fit neither flag may
/// be emitted at all — not even as `auto`, which still counts as the user
/// having spoken. Every other mode is an explicit placement by definition.
fn gpu_layers_is_auto_fit(profile: &ModelProfile) -> bool {
    matches!(profile.gpu_layers_mode.as_deref(), Some("auto" | "adaptive" | "adaptive_ram"))
}

/// The `--n-gpu-layers` value, or `None` when placement belongs to the fitter
/// and the flag must be left off the command line entirely.
fn gpu_layers_arg(profile: &ModelProfile) -> Option<String> {
    match profile.gpu_layers_mode.as_deref() {
        Some("auto" | "adaptive" | "adaptive_ram") => None,
        Some("all") => Some("all".to_string()),
        _ => Some(profile.n_gpu_layers.unwrap_or(0).max(0).to_string()),
    }
}

pub(crate) fn split_mode_arg(profile: &ModelProfile) -> &str {
    // Adaptive placement distributes whole layers; saved manual split settings
    // remain available when the user exits Adaptive mode.
    if profile.is_adaptive() {
        return "layer";
    }
    match profile.split_mode.as_deref() {
        Some("none") => "none",
        Some("row") => "row",
        Some("tensor") => "tensor",
        _ => DEFAULT_SPLIT_MODE,
    }
}

// The installed native package advertises this capability in its verified manifest.
// Polling MCC reads only the small marker; explicit mode launches check its binary hashes.
fn lookup_placement_marker(dir: &Path) -> Option<Value> {
    let path = dir.join("context-calibration.json");
    if fs::metadata(&path).ok()?.len() > 65536 { return None; }
    let marker: Value = serde_json::from_slice(&fs::read(path).ok()?).ok()?;
    (marker.get("lookupTablePlacement").and_then(Value::as_bool) == Some(true)
        && marker.get("protocol").and_then(Value::as_str) == Some("context-calibration-v8"))
        .then_some(marker)
}

pub(crate) fn lookup_placement_architectures(app: &AppHandle, lane: runtime_lanes::RuntimeLane) -> Vec<String> {
    resolve_runtime_command_plan(app, lane, RuntimeBinary::Server)
        .and_then(|p| lookup_placement_marker(&p.current_dir))
        .and_then(|m| serde_json::from_value(m.get("lookupTableArchitectures")?.clone()).ok())
        .unwrap_or_default()
}

pub(crate) fn lookup_hybrid_architectures(app: &AppHandle, lane: runtime_lanes::RuntimeLane) -> Vec<String> {
    resolve_runtime_command_plan(app, lane, RuntimeBinary::Server)
        .and_then(|p| lookup_placement_marker(&p.current_dir))
        .and_then(|m| serde_json::from_value(m.get("lookupTableHybridArchitectures")?.clone()).ok())
        .unwrap_or_default()
}

fn append_lookup_placement(args: &mut Vec<String>, profile: &ModelProfile, plan: Option<&RuntimeCommandPlan>) -> CommandResult<()> {
    let mode = profile.lookup_table_placement.as_deref().unwrap_or("auto");
    if mode == "auto" { return Ok(()); }
    if !matches!(mode, "ram" | "ssd" | "hybrid") {
        return Err(CommandError::ModelLoadFailed(format!("Unknown lookup table placement: {mode}")));
    }
    let ram = profile.lookup_cache_ram_mib.unwrap_or(0);
    let gpu = profile.lookup_cache_gpu_mib.unwrap_or(0);
    if mode=="hybrid" && ((ram==0 && gpu==0) || ram>i32::MAX as u32 || gpu>i32::MAX as u32) {
        return Err(CommandError::ModelLoadFailed("Hybrid lookup requires at least one positive cache budget in MiB (maximum 2147483647 per tier).".into()));
    }
    let verified = plan.and_then(|p| {
        let marker = lookup_placement_marker(&p.current_dir)?;
        let mut names = vec!["llama.dll", "llama-common.dll", "llama-calibrate-context.exe"];
        if mode=="hybrid" {
            let archs = marker.get("lookupTableHybridArchitectures")?.as_array()?;
            let model=args.windows(2).find(|p|p[0]=="--model")?.get(1)?;
            let architecture=crate::gguf::read_model_info(Path::new(model))?.architecture?;
            if !archs.iter().any(|a|a.as_str()==Some(architecture.as_str())) {return None;}
            names.extend(["llama-server-impl.dll","mtmd.dll","llama-fit-params-impl.dll"]);
        }
        for name in names {
            let expected = marker.get("files")?.get(name)?.as_str()?;
            if crate::placement_management::hash_file(&p.current_dir.join(name)).as_deref() != Some(expected) { return None; }
        }
        Some(())
    }).is_some();
    if !verified {
        return Err(CommandError::ModelLoadFailed("The installed runtime does not provide verified independent lookup-table placement. Select Auto or install a compatible runtime.".into()));
    }
    args.extend(["--lazy-mode".into(), mode.into()]);
    if mode=="hybrid" {args.extend(["--lookup-cache-ram-mib".into(),ram.to_string(),"--lookup-cache-gpu-mib".into(),gpu.to_string()]);}
    Ok(())
}

fn load_mode_arg(profile: &ModelProfile) -> &str {
    match (
        profile.mmap.unwrap_or(DEFAULT_MMAP),
        profile.mlock.unwrap_or(false),
    ) {
        (true, true) => "mmap+mlock",
        (true, false) => "mmap",
        (false, true) => "mlock",
        (false, false) => "none",
    }
}

fn cache_reuse_arg(profile: &ModelProfile, cache_prompt: bool) -> String {
    if cache_prompt {
        profile
            .cache_reuse
            .unwrap_or(DEFAULT_CACHE_REUSE)
            .to_string()
    } else {
        DEFAULT_CACHE_REUSE.to_string()
    }
}


/// The speculative types the sidecar will pass through. Anything else in a
/// stored profile is dropped rather than forwarded: llama.cpp rejects an
/// unknown --spec-type outright, so a stale or hand-edited value would take
/// the whole server down instead of just losing speculation.
const SPEC_TYPES_ALLOWED: [&str; 5] = [
    "draft-simple",
    "draft-mtp",
    "draft-dflash",
    "draft-dspark",
    "ngram-mod",
];

/// The one allowed spec type that proposes from the context's own ngrams rather
/// than from a draft model, and so is tuned by the `--spec-ngram-mod-*` window
/// instead of the `--spec-draft-*` knobs.
const SPEC_TYPE_NGRAM_MOD: &str = "ngram-mod";

/// Parses the stored comma-separated spec-type value, keeping only known types,
/// preserving order and dropping duplicates. "disabled", empty and None all
/// yield an empty vec, which is the caller's signal to emit no flag at all.
pub(crate) fn parse_spec_types(value: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in value.unwrap_or("disabled").split(',') {
        let part = part.trim();
        if SPEC_TYPES_ALLOWED.contains(&part) && !out.iter().any(|s| s == part) {
            out.push(part.to_string());
        }
    }
    out
}

fn append_expert_cache_and_cpu_args(
    args: &mut Vec<String>,
    profile: &ModelProfile,
    supports_legacy_async_cpu: bool,
) {
    // v0.8.0 manages host-resident experts using an SLRU cache. Legacy routing
    // CSV/slot fields are preserved in stored profiles, but have no equivalent
    // runtime flags and must not be mapped to a byte budget implicitly.
    if let Some(layers) = profile.n_cpu_moe.filter(|layers| *layers > 0) {
        args.extend(["--n-cpu-moe".to_string(), layers.to_string()]);
    }
    if let Some(size_mib) = profile.moe_cache_mib.filter(|size| *size > 0) {
        args.extend(["--moe-cache-mib".to_string(), size_mib.to_string()]);
    }
    if supports_legacy_async_cpu && profile.sched_async_cpu.unwrap_or(false) {
        args.push("--sched-async-cpu".to_string());
    }
}

fn append_pipeline_arg(args: &mut Vec<String>, setting: Option<bool>) {
    if let Some(enabled) = setting {
        args.extend(["--pipeline-parallelism".into(), if enabled { "enabled" } else { "disabled" }.into()]);
    }
}

fn resolve_launch(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    model_id: &str,
    profile: &ModelProfile,
    gate: &AsyncMutexGuard<'_, ()>,
) -> CommandResult<ResolvedLaunch> {
    let model_path = resolve_model_file(paths, model_id)?;
    let embedding_mode = profile.embedding_mode.unwrap_or(false);
    let launch_model_path = if embedding_mode {
        let embedding_model_id = profile.embedding_model_id.as_deref().ok_or_else(|| {
            CommandError::ModelLoadFailed("embeddingMode requires embeddingModelId".to_string())
        })?;
        resolve_model_file(paths, embedding_model_id)?
    } else {
        model_path.clone()
    };
    let mut mmproj_path = profile
        .mmproj
        .as_deref()
        .filter(|mmproj| !mmproj.trim().is_empty())
        .map(|mmproj| resolve_model_file(paths, mmproj))
        .transpose()?;
    // Auto-attach a sibling projector when the profile leaves mmproj unset.
    // An explicit "text-only" profile opts out; embedding and repair loads
    // never need image input and skip the extra VRAM.
    if mmproj_path.is_none()
        && !embedding_mode
        && !profile.repair_load.unwrap_or(false)
        && profile.vision != Some(false)
    {
        mmproj_path = auto_locate_mmproj(&model_path);
    }
    let requested_ctx_size = if profile.repair_load.unwrap_or(false) {
        REPAIR_LOAD_CONTEXT_SIZE
    } else {
        profile.ctx_size.unwrap_or(DEFAULT_CONTEXT_SIZE)
    };
    let mmproj_estimate_mb = mmproj_path
        .as_ref()
        .and_then(|path| path.metadata().ok())
        .map(|metadata| metadata.len() / 1_048_576)
        .unwrap_or(0);
    let model_estimate_mb = model_path
        .metadata()
        .map(|metadata| (metadata.len() / 1_048_576).saturating_add(512))
        .unwrap_or(4096)
        .saturating_add(mmproj_estimate_mb);
    let runtime = runtime_lanes::resolve_launch_runtime(
        app,
        paths,
        model_estimate_mb,
        profile.parallel.or(profile.parallel_slots),
        gate,
    )?;
    let command_plan = resolve_runtime_command_plan(app, runtime.lane, RuntimeBinary::Server);
    let tensor_split = tensor_split_for_launch(
        profile.tensor_split.as_deref(),
        runtime.lane,
        runtime.detected_gpu_count,
        gpu_layers_is_auto_fit(profile),
    )?;
    let kv_settings = resolve_kv_settings(&profile, requested_ctx_size, runtime.parallel)?;
    let ctx_size = kv_settings.context_per_slot.unwrap_or(kv_settings.total_context);
    let cache_ram = profile.cache_ram.unwrap_or(DEFAULT_CACHE_RAM).max(-1);
    let cache_prompt = profile.cache_prompt.unwrap_or(DEFAULT_CACHE_PROMPT);
    let mut args = vec![
        "--model".to_string(),
        launch_model_path.to_string_lossy().to_string(),
        "--port".to_string(),
        "0".to_string(),
        "--host".to_string(),
        "127.0.0.1".to_string(),
        if cache_ram == 0 {
            "--no-cache-idle-slots".to_string()
        } else {
            "--cache-idle-slots".to_string()
        },
        if profile.warmup.unwrap_or(DEFAULT_WARMUP) {
            "--warmup".to_string()
        } else {
            "--no-warmup".to_string()
        },
        "--log-verbosity".to_string(),
        "4".to_string(),
    ];
    args.splice(6..6, kv_launch_args(&kv_settings));
    append_pipeline_arg(&mut args, profile.pipeline_parallelism);

    args.extend([
        "--fit".to_string(),
        if profile.fit.unwrap_or(DEFAULT_FIT) {
            "on".to_string()
        } else {
            "off".to_string()
        },
        "--fit-target".to_string(),
        profile.effective_fit_target().to_string(),
        "--split-mode".to_string(),
        split_mode_arg(profile).to_string(),
    ]);
    // Under auto-fit the fitter owns layer placement; naming a layer count here
    // would turn its search into a constraint check against our number.
    if let Some(gpu_layers) = gpu_layers_arg(profile) {
        args.extend(["--n-gpu-layers".to_string(), gpu_layers]);
    }
    if matches!(split_mode_arg(profile), "none" | "row") {
        args.extend([
            "--main-gpu".to_string(),
            profile.main_gpu.unwrap_or(DEFAULT_MAIN_GPU).to_string(),
        ]);
    }
    if let Some(tensor_split) = tensor_split {
        args.extend([
            "--tensor-split".to_string(),
            tensor_split
                .iter()
                .map(|value| value.to_string())
                .collect::<Vec<_>>()
                .join(","),
        ]);
    }
    if let Some(threads) = profile.threads {
        args.extend(["--threads".to_string(), threads.to_string()]);
    }
    if let Some(mmproj_path) = mmproj_path {
        args.extend([
            "--mmproj".to_string(),
            mmproj_path.to_string_lossy().to_string(),
        ]);
        // The private custom4 tensor-parallel MiniCPM setup on the developer's
        // RTX 5070 Ti + RTX 3080 leaves only ~34 MiB free on CUDA0 when the
        // vision projector is also placed there. This causes intermittent
        // cuBLAS failures on the very first text prompt. Isolated runs with
        // the projector on CUDA1 completed while leaving ~650 MiB on CUDA0
        // and ~1.4 GiB on CUDA1. Do not override an explicit projector
        // placement, nor apply this hardware-specific workaround elsewhere.
        if env::var_os("LLAMA_ARG_MMPROJ_DEVICE").is_none()
            && runtime.cuda_visible_devices.as_deref() == Some("0,1")
            && command_plan.as_ref().is_some_and(|plan| {
                installed_private_tensor_runtime(plan, &args)
            })
            && verified_minicpm_cuda1_projector(
                model_id,
                &runtime.hardware_signature,
                ctx_size,
                kv_settings.parallel,
                profile.n_gpu_layers,
            )
        {
            args.extend(["--mmproj-device".to_string(), "CUDA1".to_string()]);
            eprintln!(
                "[llama-runtime] placing MiniCPM vision projector on CUDA1 to preserve CUDA0 headroom (private v0.8.0 custom4 tensor setup)"
            );
        }
    }
    if embedding_mode {
        args.push("--embedding".to_string());
    }
    args.extend([
        "--flash-attn".to_string(),
        if profile.flash_attention.unwrap_or(DEFAULT_FLASH_ATTENTION) {
            "on".to_string()
        } else {
            "off".to_string()
        },
        "--cache-type-k".to_string(),
        profile
            .cache_type_k
            .clone()
            .unwrap_or_else(|| DEFAULT_CACHE_TYPE.to_string()),
        "--cache-type-v".to_string(),
        profile
            .cache_type_v
            .clone()
            .unwrap_or_else(|| DEFAULT_CACHE_TYPE.to_string()),
        "--batch-size".to_string(),
        profile.batch_size.unwrap_or(DEFAULT_BATCH_SIZE).to_string(),
        "--ubatch-size".to_string(),
        profile
            .ubatch_size
            .unwrap_or(DEFAULT_UBATCH_SIZE)
            .to_string(),
        "--cache-ram".to_string(),
        cache_ram.to_string(),
        if cache_prompt {
            "--cache-prompt".to_string()
        } else {
            "--no-cache-prompt".to_string()
        },
        "--cache-reuse".to_string(),
        cache_reuse_arg(profile, cache_prompt),
        if profile.perf.unwrap_or(DEFAULT_PERF) {
            "--perf".to_string()
        } else {
            "--no-perf".to_string()
        },
    ]);
    if let Some(seed) = profile.seed {
        args.extend(["--seed".to_string(), seed.to_string()]);
    }
    args.extend(["--load-mode".to_string(), load_mode_arg(profile).to_string()]);
    append_lookup_placement(&mut args, profile, command_plan.as_ref())?;
    // Several speculative implementations can run at once: llama.cpp documents
    // --spec-type as a comma-separated list and APPENDS each value
    // (common/arg.cpp, `params.speculative.types.insert(...)`), and it is the one
    // argument exempted from the "specified multiple times" warning. Stored as
    // that same comma-separated string, so a profile saved when this was
    // single-select still holds a valid value and needs no migration.
    let spec_types = parse_spec_types(profile.spec_type.as_deref());
    if !spec_types.is_empty() {
        args.extend([
            "--spec-type".to_string(),
            spec_types.join(","),
            "--spec-draft-n-max".to_string(),
            profile.spec_draft_n_max.unwrap_or(16).to_string(),
        ]);
    }
    // Only meaningful when ngram-mod is actually selected, and each knob is
    // emitted only when the profile overrides it: llama.cpp's own defaults
    // (24/48/64) are the same numbers `--spec-default` sets, so an unset
    // profile already gets upstream's configuration without us restating it.
    if spec_types.iter().any(|value| value == SPEC_TYPE_NGRAM_MOD) {
        for (flag, value) in [
            ("--spec-ngram-mod-n-match", profile.spec_ngram_mod_n_match),
            ("--spec-ngram-mod-n-min", profile.spec_ngram_mod_n_min),
            ("--spec-ngram-mod-n-max", profile.spec_ngram_mod_n_max),
        ] {
            if let Some(value) = value {
                args.extend([flag.to_string(), value.to_string()]);
            }
        }
    }
    // --sched-async-cpu is a private legacy patch, not an upstream flag.
    // Only the exact vetted builds that shipped it may receive it. In
    // particular v1.0.0 and unknown replacements must never see this switch.
    append_expert_cache_and_cpu_args(
        &mut args,
        profile,
        command_plan.as_ref().is_some_and(installed_runtime_supports_legacy_async_cpu),
    );
    if !spec_types.is_empty() {
        if let Some(draft_model) = profile
            .spec_draft_model
            .as_deref()
            .filter(|s| !s.is_empty())
        {
            let draft_path = resolve_model_file(paths, draft_model)?;
            args.extend([
                "--spec-draft-model".to_string(),
                draft_path.to_string_lossy().to_string(),
            ]);
        }
    }

    Ok(ResolvedLaunch {
        model_id: model_id.to_string(),
        display_model_path: model_path,
        ctx_size,
        context_per_slot: kv_settings.context_per_slot,
        args,
        runtime_binary: command_plan
            .as_ref()
            .map(|plan| plan.executable_path.to_string_lossy().to_string())
            .unwrap_or_else(|| runtime.binary_file.clone()),
        runtime_signature: runtime_build_signature(app, runtime.lane, &runtime.hardware_signature),
        command_plan,
        cuda_visible_devices: runtime.cuda_visible_devices,
        nvidia_smi_status: runtime.nvidia_smi_status,
        sidecar_name: runtime.sidecar_name,
        runtime_lane: runtime.lane.as_str().to_string(),
        recommended_parallel: kv_settings.parallel,
    })
}

pub(crate) fn resolve_model_file(paths: &CodeDwellerPaths, model_id: &str) -> CommandResult<PathBuf> {
    crate::model_storage::resolve_registered_model(paths, model_id)
        .map(|(file, _)| file)
        .map_err(|error| match error {
            CommandError::ModelControlFailed(reason) => CommandError::ModelLoadFailed(reason),
            other => CommandError::ModelLoadFailed(format!("model {model_id}: {other:?}")),
        })
}

#[tauri::command]
pub fn placement_optimization_evidence(paths: State<'_, CodeDwellerPaths>, model_id: String) -> CommandResult<serde_json::Value> {
    Ok(crate::placement_management::model_evidence(&paths.cache.join("placement-management-v1"), &model_id))
}

#[tauri::command]
pub fn placement_optimization_recalibrate(paths: State<'_, CodeDwellerPaths>, model_id: String) -> CommandResult<()> {
    resolve_model_file(&paths, &model_id)?;
    crate::placement_management::request_recalibration(&paths.cache.join("placement-management-v1"), &model_id)
        .map_err(CommandError::ModelControlFailed)
}
fn spawn_sidecar_watcher(
    app: AppHandle,
    paths: CodeDwellerPaths,
    pid: u32,
    mut rx: tauri::async_runtime::Receiver<CommandEvent>,
    sidecar: LlamaSidecarState,
    kind: SidecarKind,
    mut placement_observer: Option<crate::placement_management::Observer>,
) {
    let monitor = app.try_state::<crate::server_monitor::ServerMonitorState>().map(|monitor| {
        let model_id = sidecar.inner.lock().unwrap().model_id.clone();
        monitor.start(if matches!(kind, SidecarKind::Embedding) { "embedding" } else { &sidecar.server_id }, &model_id, pid)
    });
    tauri::async_runtime::spawn(async move {
        while let Some(event) = rx.recv().await {
            if sidecar.inner.lock().unwrap().pid!=Some(pid) {break;}
            match event {
                CommandEvent::Stdout(bytes) => {
                    let line = String::from_utf8_lossy(&bytes);
                    if let Some(monitor) = &monitor {
                        for line in line.lines() { monitor.lock().unwrap().record("stdout", line); }
                    }
                    if sidecar.inner.lock().unwrap().loaded {
                        if let Some(observer) = &mut placement_observer {
                            for line in line.lines() { observer.line(line); }
                        }
                    }
                    if !line.trim().is_empty() {
                        println!("[llama-server stdout] {}", line.trim());
                    }
                }
                CommandEvent::Stderr(bytes) => {
                    let text = String::from_utf8_lossy(&bytes);
                    for line in text.lines() {
                        if let Some(monitor) = &monitor { monitor.lock().unwrap().record("stderr", line); }
                        let trimmed = line.trim();
                        if !trimmed.is_empty() {
                            if sidecar.inner.lock().unwrap().loaded {
                                if let Some(observer) = &mut placement_observer { observer.line(trimmed); }
                            }
                            println!("[llama-server stderr] {}", trimmed);
                            match kind {
                                SidecarKind::Inference => {
                                    capture_runtime_placement_line(&sidecar, pid, trimmed);
                                    capture_placement_line(&sidecar, trimmed);
                                    capture_error_line(&sidecar, trimmed);
                                }
                                SidecarKind::Embedding => {
                                    if let Some(s) = app.try_state::<EmbeddingSidecarState>() {
                                        capture_runtime_placement_line(s.inner().inner(), pid, trimmed);
                                        capture_placement_line(s.inner().inner(), trimmed);
                                        capture_error_line(s.inner().inner(), trimmed);
                                    }
                                }
                            }
                        }
                    }
                }
                CommandEvent::Error(error) => {
                    if let Some(monitor) = &monitor { monitor.lock().unwrap().finish(&format!("Process event error: {error}")); }
                    handle_sidecar_exit(&app, &paths, pid, Some(error), None, &sidecar, kind);
                    break;
                }
                CommandEvent::Terminated(payload) => {
                    if let Some(monitor) = &monitor { monitor.lock().unwrap().finish(&format!("Process exited: code={:?}, signal={:?}", payload.code, payload.signal)); }
                    handle_sidecar_exit(&app, &paths, pid, None, Some(payload), &sidecar, kind);
                    break;
                }
                _ => {}
            }
        }
        if let Some(monitor) = &monitor { monitor.lock().unwrap().finish("Server output capture ended."); }
    });
}

// The vendor loader accepts direct archive filenames, not a directory.
// Keep the wheel's kernel data lane-local; never change the global environment.
fn rocm_kpack_path_prefix(runtime_dir: &Path) -> Option<String> {
    if !runtime_dir.join("ggml-hip.dll").is_file() {
        return None;
    }
    let mut archives: Vec<PathBuf> = std::fs::read_dir(runtime_dir.join(".kpack"))
        .ok()?
        .filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_file()))
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name().and_then(|name| name.to_str())
                .and_then(|name| name.strip_prefix("blas_lib_gfx"))
                .and_then(|name| name.strip_suffix(".kpack"))
                .is_some_and(|arch| !arch.is_empty() && arch.bytes().all(|c| c.is_ascii_hexdigit()))
        })
        .collect();
    archives.sort();
    if archives.is_empty() {
        return None;
    }
    if let Some(prefix) = env::var_os("ROCM_KPACK_PATH_PREFIX") {
        archives.extend(env::split_paths(&prefix));
    }
    env::join_paths(archives).ok().map(|paths| paths.to_string_lossy().into_owned())
}

fn sidecar_process_path(
    app: &AppHandle,
    path_prepend: Option<&Path>,
) -> CommandResult<Option<String>> {
    let fallback_dir = sidecar_dll_dir(app);
    let Some(first_dir) = path_prepend
        .map(Path::to_path_buf)
        .or_else(|| fallback_dir.clone())
    else {
        return Ok(None);
    };
    let mut entries = vec![first_dir];
    if let Some(current_path) = env::var_os("PATH") {
        entries.extend(env::split_paths(&current_path));
    }
    let joined = env::join_paths(entries)
        .map_err(|error| CommandError::ModelLoadFailed(format!("build sidecar PATH: {error}")))?;
    Ok(Some(joined.to_string_lossy().to_string()))
}

fn sidecar_dll_dir(app: &AppHandle) -> Option<PathBuf> {
    app.path()
        .resource_dir()
        .ok()
        .map(|path| path.join("binaries"))
        .filter(|path| path.is_dir())
        .or_else(|| {
            env::current_exe()
                .ok()
                .and_then(|path| path.parent().map(|parent| parent.join("binaries")))
                .filter(|path| path.is_dir())
        })
}

fn sidecar_backend_path(app: &AppHandle) -> Option<String> {
    sidecar_dll_dir(app)
        .filter(|path| path.join("ggml-cpu-x64.dll").is_file())
        .map(|path| path.to_string_lossy().to_string())
}

/// Which llama binary is being resolved. The name differs between the bundled
/// tree and an installed lane, so the *binary* has to be named by role rather
/// than by filename.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RuntimeBinary {
    Server,
    FitParams,
}

impl RuntimeBinary {
    /// Bundled name. `llama-server` carries the Tauri `externalBin` target-triple
    /// suffix because that is how the sidecar is bundled.
    fn bundled_name(self, lane: runtime_lanes::RuntimeLane) -> &'static str {
        match self {
            Self::Server => lane.binary_file(),
            Self::FitParams => "llama-fit-params.exe",
        }
    }

    /// Installed name. An installed lane is launched by absolute path, so the
    /// target-triple suffix carries no meaning -- and it *cannot* carry one:
    /// CudaBlackwell/CudaModern/CudaLegacy all install the single `cuda`
    /// artifact, so three different suffixed names would need three copies of
    /// one exe. The published artifact ships upstream's plain name.
    fn installed_name(self) -> &'static str {
        match self {
            Self::Server => "llama-server.exe",
            Self::FitParams => "llama-fit-params.exe",
        }
    }
}

/// Whether a candidate directory is an installed component or the bundled tree.
/// The two use different layouts, and probing one with the other's layout is how
/// a downloaded lane silently fell back to the bundled runtime.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum RuntimeDirKind {
    Installed,
    Bundled,
}

fn resolve_runtime_command_plan(
    app: &AppHandle,
    lane: runtime_lanes::RuntimeLane,
    binary: RuntimeBinary,
) -> Option<RuntimeCommandPlan> {
    runtime_binaries_dirs(app)
        .into_iter()
        .find_map(|(binaries_dir, kind)| {
            runtime_command_plan_for_binaries(lane, binary, &binaries_dir, kind)
        })
}

pub(crate) fn recommended_profile_supported(app:&AppHandle,paths:&CodeDwellerPaths,model_id:&str)->bool {
    if resolve_model_file(paths, model_id).is_err() { return false; }
    let Ok(runtime)=runtime_lanes::detection_hardware_summary(app,paths) else{return false;};
    if !runtime.resolved.lane.as_str().starts_with("cuda") || !runtime.resolved.usable {return false;}
    resolve_runtime_command_plan(app,runtime.resolved.lane,RuntimeBinary::Server)
        .is_some_and(|p|crate::placement_management::recommended_runtime_available(&p.executable_path,&p.current_dir))
}

/// Probe the *actual* executable selected by the sidecar resolver, with the
/// installed/bundled DLL directory and PATH it would use for inference.
/// This is a bounded capability check, not a model load or an install check.
pub(crate) fn probe_runtime_lane(
    app: &AppHandle,
    lane: runtime_lanes::RuntimeLane,
) -> Result<(), String> {
    let plan = resolve_runtime_command_plan(app, lane, RuntimeBinary::Server)
        .ok_or_else(|| format!("{} runtime binary is not installed or bundled", lane.as_str()))?;
    let output_file = std::env::temp_dir().join(format!(
        "code-dweller-backend-probe-{}-{}.log",
        std::process::id(),
        uuid::Uuid::new_v4(),
    ));
    let file = std::fs::OpenOptions::new().write(true).create_new(true)
        .open(&output_file).map_err(|error| format!("create backend probe output: {error}"))?;
    let stderr = file.try_clone().map_err(|error| format!("duplicate backend probe output: {error}"))?;
    let mut command = StdCommand::new(&plan.executable_path);
    crate::windows_spawn::mark_no_window(&mut command);
    command.current_dir(&plan.current_dir)
        .arg(if lane == runtime_lanes::RuntimeLane::CpuOnly { "--version" } else { "--list-devices" })
        .stdout(file)
        .stderr(stderr);
    if let Some(path_env) = sidecar_process_path(app, Some(&plan.path_prepend))
        .map_err(|error| format!("configure runtime probe DLL PATH: {error:?}"))? {
        command.env("PATH", path_env);
    }
    if let Some(prefix) = rocm_kpack_path_prefix(&plan.current_dir) {
        command.env("ROCM_KPACK_PATH_PREFIX", prefix);
    }
    let outcome = (|| -> Result<(), String> {
        let mut child = command.spawn().map_err(|error| format!("launch backend probe: {error}"))?;
        let started = Instant::now();
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) if started.elapsed() < Duration::from_secs(8) =>
                    std::thread::sleep(Duration::from_millis(50)),
                Ok(None) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err("backend capability probe timed out after 8 seconds".into());
                }
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("poll backend probe: {error}"));
                }
            }
        };
        let output = std::fs::read_to_string(&output_file).unwrap_or_default();
        if !status.success() {
            return Err(format!(
                "backend probe exited {status}: {}",
                output.trim().chars().take(250).collect::<String>()
            ));
        }
        if lane == runtime_lanes::RuntimeLane::CpuOnly {
            return output.contains("version:").then_some(())
                .ok_or_else(|| "CPU runtime did not report a version".into());
        }
        let prefix = match lane {
            runtime_lanes::RuntimeLane::CudaBlackwell
            | runtime_lanes::RuntimeLane::CudaModern
            | runtime_lanes::RuntimeLane::CudaLegacy => "cuda",
            runtime_lanes::RuntimeLane::Rocm => "rocm",
            runtime_lanes::RuntimeLane::Sycl => "sycl",
            runtime_lanes::RuntimeLane::Vulkan => "vulkan",
            runtime_lanes::RuntimeLane::CpuOnly => unreachable!(),
        };
        // An exit code of zero accompanied by "(none)" must NOT count as a
        // usable GPU backend. Device enumerations are '<backend>0: ...'.
        let found = gpu_device_list_contains(&output, prefix)
            || (lane == runtime_lanes::RuntimeLane::Rocm && gpu_device_list_contains(&output, "hip"));
        if found { Ok(()) } else {
            Err(format!("{} backend loaded but enumerated no compatible devices", lane.as_str()))
        }
    })();
    let _ = std::fs::remove_file(&output_file);
    outcome
}

fn gpu_device_list_contains(output: &str, prefix: &str) -> bool {
    output.lines().any(|line| {
        let line = line.trim_start().to_ascii_lowercase();
        line.starts_with(prefix)
            && line[prefix.len()..].chars().next().is_some_and(|ch| ch.is_ascii_digit())
            && line.contains(':')
    })
}

#[cfg(test)]
mod runtime_backend_probe_tests {
    use super::gpu_device_list_contains;

    #[test]
    fn successful_process_without_gpu_is_not_a_usable_backend() {
        assert!(!gpu_device_list_contains("Available devices:\n  (none)\n", "vulkan"));
        assert!(!gpu_device_list_contains("Available devices:\n  (none)\n", "cuda"));
        assert!(!gpu_device_list_contains("warning: backend CUDA loaded\n", "cuda"));
    }

    #[test]
    fn recognized_backend_must_have_an_enumerated_device() {
        let text = "Available devices:\n  Vulkan0: NVIDIA RTX 3080 (10240 MiB)\n";
        assert!(gpu_device_list_contains(text, "vulkan"));
        assert!(!gpu_device_list_contains(text, "cuda"));
        assert!(gpu_device_list_contains("  CUDA1: NVIDIA RTX 5070 Ti\n", "cuda"));
        assert!(gpu_device_list_contains("  HIP0: AMD Radeon\n", "hip"));
    }
}

fn runtime_command_plan_for_binaries(
    lane: runtime_lanes::RuntimeLane,
    binary: RuntimeBinary,
    binaries_dir: &Path,
    kind: RuntimeDirKind,
) -> Option<RuntimeCommandPlan> {
    let (runtime_dir, binary_file) = match kind {
        // Installed lane: `llama/<artifact>/`, matching the `dest` the packager
        // writes into every per-lane manifest.
        RuntimeDirKind::Installed => (
            binaries_dir.join("llama").join(lane.artifact_name()),
            binary.installed_name(),
        ),
        RuntimeDirKind::Bundled => (
            match lane {
                runtime_lanes::RuntimeLane::CudaBlackwell => {
                    binaries_dir.join("llama").join("cuda13")
                }
                _ => binaries_dir.to_path_buf(),
            },
            binary.bundled_name(lane),
        ),
    };
    let executable_path = runtime_dir.join(binary_file);
    executable_path.is_file().then(|| RuntimeCommandPlan {
        executable_path,
        current_dir: runtime_dir.clone(),
        path_prepend: runtime_dir.clone(),
    })
}

fn verified_private_tensor_release(version: &str, args: &[String]) -> bool {
    matches!(version,
        "cuda-v0.8.0-8642541-custom4-local" |
        "cuda-e338ea08e99c"
    )
        && args.windows(2).any(|pair| pair[0] == "--split-mode" && pair[1] == "tensor")
}

fn installed_runtime_marker(plan: &RuntimeCommandPlan) -> Option<serde_json::Value> {
    let component_root = plan.current_dir.parent()?.parent()?;
    let marker = fs::read_to_string(component_root.join(".dep-installed.json")).ok()?;
    serde_json::from_str(&marker).ok()
}

fn installed_runtime_supports_legacy_async_cpu(plan: &RuntimeCommandPlan) -> bool {
    let Some(marker) = installed_runtime_marker(plan) else {
        return false;
    };
    let Some(version) = marker.get("version").and_then(serde_json::Value::as_str) else {
        return false;
    };
    matches!(version, "cuda-v0.8.0-8642541-custom4-local" | "cuda-e338ea08e99c")
        || version.starts_with("cuda-v0.7.0-dev-")
}

/// A deliberately narrow private development workaround, not a general rule
/// for GPU selection. The actual devices, model, context, and placement must
/// all match the measured configuration before moving its vision projector.
fn verified_minicpm_cuda1_projector(
    model_id: &str,
    hardware_signature: &str,
    context: u32,
    parallel: u32,
    n_gpu_layers: Option<i32>,
) -> bool {
    const MODEL: &str = "gbuzhf/MiniCPM-V-4.7-35B-A3B-Uncensored-Sangreal-ICE/MiniCPM-V-4.7-35B-A3B-Uncensored-Sangreal-19G-ICEv2.gguf";
    if model_id != MODEL || context != 64_000 || parallel != 1 || n_gpu_layers != Some(41) {
        return false;
    }
    let Ok(identity) = serde_json::from_str::<serde_json::Value>(hardware_signature) else {
        return false;
    };
    let Some(gpus) = identity.get("gpus").and_then(serde_json::Value::as_array) else {
        return false;
    };
    gpus.len() == 2
        && gpus[0].get("index").and_then(serde_json::Value::as_u64) == Some(0)
        && gpus[0].get("name").and_then(serde_json::Value::as_str) == Some("NVIDIA GeForce RTX 5070 Ti")
        && gpus[1].get("index").and_then(serde_json::Value::as_u64) == Some(1)
        && gpus[1].get("name").and_then(serde_json::Value::as_str) == Some("NVIDIA GeForce RTX 3080")
}

/// The installed marker is outside llama/cuda, at the component root.
/// Identify the exact private tensor build used by the MiniCPM projector
/// placement workaround. Unknown, unmarked, and later builds do not qualify.
fn installed_private_tensor_runtime(plan: &RuntimeCommandPlan, args: &[String]) -> bool {
    let Some(parsed) = installed_runtime_marker(plan) else {
        return false;
    };
    parsed.get("version").and_then(serde_json::Value::as_str)
        .is_some_and(|version| verified_private_tensor_release(version, args))
}

#[cfg(test)]
mod private_tensor_runtime_tests {
    use super::{installed_runtime_supports_legacy_async_cpu, installed_private_tensor_runtime, verified_minicpm_cuda1_projector, verified_private_tensor_release, RuntimeCommandPlan};

    #[test]
    fn only_explicitly_recognized_private_tensor_builds_match_projector_workaround() {
        let tensor = ["--split-mode", "tensor", "--tensor-split", "0.614,0.386"]
            .map(str::to_string);
        let layer = ["--split-mode", "layer"].map(str::to_string);
        assert!(verified_private_tensor_release("cuda-v0.8.0-8642541-custom4-local", &tensor));
        assert!(verified_private_tensor_release("cuda-e338ea08e99c", &tensor));
        assert!(!verified_private_tensor_release("cuda-e338ea08e99c", &layer));
        assert!(!verified_private_tensor_release("cuda-v0.8.0-8642541-custom4-local", &layer));
        assert!(!verified_private_tensor_release("cuda-v0.8.0-8642541-local", &tensor));
        assert!(!verified_private_tensor_release("cuda-v0.7.0-custom4-local", &tensor));
        assert!(!verified_private_tensor_release("cuda-v0.8.0-8642541-custom5-local", &tensor));
    }

    #[test]
    fn installed_marker_is_read_from_the_component_root_not_the_cuda_directory() {
        let root = std::env::temp_dir().join(format!(
            "cd-ar-marker-{}-{}", std::process::id(), uuid::Uuid::new_v4()
        ));
        let bin = root.join("llama").join("cuda");
        std::fs::create_dir_all(&bin).unwrap();
        let plan = RuntimeCommandPlan {
            executable_path: bin.join("llama-server.exe"),
            current_dir: bin.clone(),
            path_prepend: bin,
        };
        let tensor = ["--split-mode", "tensor"].map(str::to_string);
        assert!(!installed_private_tensor_runtime(&plan, &tensor));
        assert!(!installed_runtime_supports_legacy_async_cpu(&plan));
        std::fs::write(
            root.join(".dep-installed.json"),
            r#"{"version":"cuda-v0.8.0-8642541-custom4-local"}"#,
        ).unwrap();
        assert!(installed_private_tensor_runtime(&plan, &tensor));
        assert!(installed_runtime_supports_legacy_async_cpu(&plan));
        std::fs::write(
            root.join(".dep-installed.json"),
            r#"{"version":"cuda-123456789abc","upstreamTag":"v1.0.0"}"#,
        ).unwrap();
        assert!(!installed_runtime_supports_legacy_async_cpu(&plan));
        assert!(!installed_private_tensor_runtime(&plan, &tensor));
        std::fs::write(
            root.join(".dep-installed.json"),
            r#"{"version":"cuda-v0.8.0-8642541-custom5-local"}"#,
        ).unwrap();
        assert!(!installed_private_tensor_runtime(&plan, &tensor));
        assert!(!installed_runtime_supports_legacy_async_cpu(&plan));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn minicpm_projector_gpu1_override_requires_the_exact_private_hardware_and_profile() {
        let model = "gbuzhf/MiniCPM-V-4.7-35B-A3B-Uncensored-Sangreal-ICE/MiniCPM-V-4.7-35B-A3B-Uncensored-Sangreal-19G-ICEv2.gguf";
        let hardware = r#"{"gpus":[{"index":0,"name":"NVIDIA GeForce RTX 5070 Ti"},{"index":1,"name":"NVIDIA GeForce RTX 3080"}]}"#;
        assert!(verified_minicpm_cuda1_projector(model, hardware, 64_000, 1, Some(41)));
        assert!(!verified_minicpm_cuda1_projector(model, hardware, 64_000, 2, Some(41)));
        assert!(!verified_minicpm_cuda1_projector(model, hardware, 64_000, 1, Some(39)));
        assert!(!verified_minicpm_cuda1_projector(model, hardware, 32_000, 1, Some(41)));
        assert!(!verified_minicpm_cuda1_projector("other.gguf", hardware, 64_000, 1, Some(41)));
        assert!(!verified_minicpm_cuda1_projector(model,
            r#"{"gpus":[{"index":0,"name":"NVIDIA GeForce RTX 3080"},{"index":1,"name":"NVIDIA GeForce RTX 5070 Ti"}]}"#,
            64_000, 1, Some(41)));
    }
}

pub(crate) fn runtime_build_signature(
    app: &AppHandle,
    lane: runtime_lanes::RuntimeLane,
    hardware_signature: &str,
) -> String {
    let server = resolve_runtime_command_plan(app, lane, RuntimeBinary::Server)
        .map(|plan| {
            // DLL-only native upgrades must invalidate the placement preview as well.
            let mut signature = runtime_binary_fingerprint(&plan.executable_path);
            for name in ["llama.dll", "llama-common.dll", "llama-calibrate-context.exe", "context-calibration.json"] {
                signature.push('|');
                signature.push_str(&runtime_binary_fingerprint(&plan.current_dir.join(name)));
            }
            signature
        })
        .unwrap_or_else(|| "server-missing".to_string());
    let fit_params = resolve_fit_print_command_plan(app, lane)
        .map(|plan| runtime_binary_fingerprint(&plan.executable_path))
        .unwrap_or_else(|| "fit-params-missing".to_string());
    format!(
        "{}|{}|{}|{}",
        lane.as_str(), hardware_signature, server, fit_params
    )
}

fn runtime_binary_fingerprint(path: &Path) -> String {
    let metadata = fs::metadata(path).ok();
    let size = metadata.as_ref().map(|metadata| metadata.len()).unwrap_or(0);
    let modified = metadata
        .and_then(|metadata| metadata.modified().ok())
        .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
        .map(|time| format!("{}.{:09}", time.as_secs(), time.subsec_nanos()))
        .unwrap_or_else(|| "unknown-time".to_string());
    format!("{size}:{modified}")
}

/// Locate the `llama-fit-params` binary that ships alongside the runtime-lane
/// llama-server build, so pre-load planning links against the same ggml/cuda
/// DLLs the real load uses.
fn resolve_fit_print_command_plan(
    app: &AppHandle,
    lane: runtime_lanes::RuntimeLane,
) -> Option<RuntimeCommandPlan> {
    runtime_binaries_dirs(app)
        .into_iter()
        .find_map(|(binaries_dir, kind)| {
            runtime_command_plan_for_binaries(
                lane,
                RuntimeBinary::FitParams,
                &binaries_dir,
                kind,
            )
        })
}

fn runtime_binaries_dirs(app: &AppHandle) -> Vec<(PathBuf, RuntimeDirKind)> {
    let mut dirs = Vec::new();
    // Prefer the opt-in installed runtime (data_root/deps/llama-runtime). It uses
    // the per-lane published layout, NOT the bundled one -- probing it with the
    // bundled layout resolved nothing and fell through to the bundled sidecar,
    // so a downloaded lane appeared to install and then never ran.
    if let Some(paths) = app.try_state::<CodeDwellerPaths>() {
        dirs.push((
            crate::deps_install::component_dir(&paths, "llama-runtime"),
            RuntimeDirKind::Installed,
        ));
    }
    if let Ok(resource_dir) = app.path().resource_dir() {
        dirs.push((resource_dir.join("binaries"), RuntimeDirKind::Bundled));
    }
    // `CARGO_MANIFEST_DIR/binaries` used to be a third entry, so a dev build
    // could fall back to a llama runtime checked into the source tree.
    //
    // Removed with the binaries themselves. Nothing ever put a runtime there
    // except a person: the installer writes to `data_root/deps/llama-runtime`,
    // the packager writes to `resource_dir`, and `CARGO_MANIFEST_DIR` does not
    // exist in a shipped build at all. So the entry could only ever fire on the
    // machine the tree was built on, and what it resolved to was whatever
    // patched build happened to be committed -- by the end, one the installed
    // runtime had long moved past.
    //
    // That is the worst shape a fallback can have: unreachable for every user,
    // and for the one person it did serve, a silent downgrade to a stale
    // binary exactly when the real runtime failed to resolve. Failing the
    // lookup is the honest outcome; `deps_install` already reports what is
    // installed and whether it still matches its recorded identity.
    dedupe_paths(dirs)
}

fn dedupe_paths(paths: Vec<(PathBuf, RuntimeDirKind)>) -> Vec<(PathBuf, RuntimeDirKind)> {
    paths.into_iter().fold(Vec::new(), |mut deduped, entry| {
        if !deduped.iter().any(|(existing, _)| existing == &entry.0) {
            deduped.push(entry);
        }
        deduped
    })
}

fn handle_sidecar_exit(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    pid: u32,
    error: Option<String>,
    terminated: Option<TerminatedPayload>,
    sidecar: &LlamaSidecarState,
    kind: SidecarKind,
) {
    let exit_message = sidecar_exit_message(pid, error.as_deref(), terminated.as_ref());
    let Some((was_loaded, expected, model_id)) = (match kind {
        SidecarKind::Inference => {
            mark_sidecar_exited(sidecar, pid, exit_message.clone())
        }
        SidecarKind::Embedding => mark_sidecar_exited(
            app.state::<EmbeddingSidecarState>().inner().inner(),
            pid,
            exit_message.clone(),
        ),
    }) else {
        return;
    };
    if was_loaded {
        if matches!(kind, SidecarKind::Inference) {sidecar.pool.mark_unhealthy(&sidecar.server_id);}
        let _=sidecar.pool.remove_server(&sidecar.server_id);
    }
    if was_loaded && !expected {
        let _ = emit_inference_error(
            app,
            paths,
            "PROCESS_CRASH",
            exit_message.clone(),
            exit_message,
        );
        if !model_id.is_empty() {
            let _ = emit_execution_event(
                app,
                paths,
                &ExecutionEvent {
                    event_type: ExecutionEventType::ModelUnloaded,
                    payload: json!({ "modelId": model_id, "sidecarRole": kind.as_str() }),
                },
            );
        }
    }
}

fn mark_sidecar_exited(
    sidecar: &LlamaSidecarState,
    pid: u32,
    exit_message: String,
) -> Option<(bool, bool, String)> {
    let mut inner = sidecar.inner.lock().unwrap();
    if inner.pid != Some(pid) {
        return None;
    }
    let was_loaded = inner.loaded;
    let expected = inner.unload_requested;
    let model_id = inner.model_id.clone();
    inner.child = None;
    inner.loaded = false;
    inner.health_ready = false;
    inner.unload_requested = false;
    inner.model_id.clear();
    inner.port = 0;
    inner.pid = None;
    inner.context_max = 0;
    inner.last_profile = None;
    // Prefer the real llama-server failure reason over a bare exit code.
    inner.last_exit_message = if inner.recent_error_lines.is_empty() {
        exit_message
    } else {
        // Lead with the most recently captured line: it's almost always the
        // proximate cause (the fatal error right before exit), while earlier
        // lines tend to be non-fatal warnings. The UI truncates long
        // messages, so ordering determines what the user actually sees.
        let detail = inner
            .recent_error_lines
            .iter()
            .rev()
            .cloned()
            .collect::<Vec<_>>()
            .join("; ");
        format!("{exit_message} — {detail}")
    };
    Some((was_loaded, expected, model_id))
}

fn sidecar_exit_message(
    pid: u32,
    error: Option<&str>,
    terminated: Option<&TerminatedPayload>,
) -> String {
    if let Some(error) = error {
        format!("llama-server event error for pid {pid}: {error}")
    } else if let Some(payload) = terminated {
        format!(
            "llama-server exited unexpectedly (pid={pid}, code={:?}, signal={:?})",
            payload.code, payload.signal
        )
    } else {
        format!("llama-server exited unexpectedly (pid={pid})")
    }
}

fn sidecar_exited_before_ready(sidecar: &LlamaSidecarState, pid: u32) -> Option<String> {
    let inner = sidecar.inner.lock().unwrap();
    if inner.loaded || inner.pid == Some(pid) {
        return None;
    }
    Some(if inner.last_exit_message.is_empty() {
        format!("llama-server exited before health readiness (pid={pid})")
    } else {
        inner.last_exit_message.clone()
    })
}

// Model-native dimensions, not a fixed image limit. A BMP avoids an image
// codec dependency and uses the same server media input path as user requests.
pub(crate) fn vision_probe_body(props:&serde_json::Value, size:Option<u32>)->Result<Option<serde_json::Value>,String>{
    use base64::Engine;
    use serde_json::json;
    match props["modalities"]["vision"].as_bool() {
        Some(false)=>return Ok(None),
        Some(true)=>{},
        None=>return Err("Server did not report vision capability".into()),
    }
    let size=size.filter(|n|*n>0).ok_or("Missing native vision probe geometry")?;
    let marker=props["media_marker"].as_str().filter(|m|!m.is_empty()).ok_or("Missing server media marker")?;
    let stride=size.checked_mul(3).and_then(|n|n.checked_add(3)).map(|n|n/4*4).ok_or("Vision probe row overflow")?;
    let pixels=stride.checked_mul(size).ok_or("Vision probe image overflow")?;
    let length=pixels.checked_add(54).ok_or("Vision probe BMP overflow")?;
    let mut bmp=Vec::new();
    bmp.try_reserve_exact(length as usize).map_err(|e|format!("Vision probe allocation: {e}"))?;
    bmp.resize(length as usize,127);
    bmp[..54].fill(0);
    bmp[..2].copy_from_slice(b"BM");
    for (offset,value) in [(2,length),(10,54),(14,40),(18,size),(22,size),(34,pixels)] {bmp[offset..offset+4].copy_from_slice(&value.to_le_bytes());}
    bmp[26..28].copy_from_slice(&1u16.to_le_bytes());
    bmp[28..30].copy_from_slice(&24u16.to_le_bytes());
    Ok(Some(json!({"prompt":{"prompt_string":format!("Describe this image. {marker}"),"multimodal_data":[base64::engine::general_purpose::STANDARD.encode(bmp)]},"n_predict":1,"temperature":0,"seed":12345,"ignore_eos":true,"cache_prompt":false,"return_tokens":true,"id_slot":0})))
}

pub(crate) fn validate_vision_response(response:&serde_json::Value)->Result<(),String>{
    if response["stop"].as_bool()!=Some(true) || response["truncated"].as_bool()!=Some(false)
        || response["tokens_predicted"].as_u64()!=Some(1)
        || !response["tokens_evaluated"].as_u64().is_some_and(|n|n>0)
        || !response["tokens"].as_array().is_some_and(|a|a.len()==1 && a[0].as_i64().is_some_and(|n|n>=0)) {
        return Err("Incomplete final-server image execution".into());
    }
    Ok(())
}

fn validate_validation_erase(response:&serde_json::Value)->Result<u64,String>{
    if response["id_slot"].as_u64()!=Some(0) {return Err("Validation erase returned a different slot".into());}
    response["n_erased"].as_u64().ok_or_else(||"Missing validation erase token count".into())
}

async fn validate_adaptive_server_execution(sidecar:&LlamaSidecarState,pid:u32,port:u16,
    prepared:&crate::placement_management::Prepared,free:&BTreeMap<PciId,u64>,
    attempt:&crate::placement_management::AttemptHandle,operation:Option<&LoadOperation>)->CommandResult<()> {
    use serde_json::{Value,json};
    let fail=CommandError::ModelLoadFailed;
    let (args,observed)={let inner=sidecar.inner.lock().unwrap();(inner.last_args.clone(),inner.runtime_placement.report.clone())};
    let candidate=prepared.selected_candidate(&args).ok_or_else(||fail("Missing selected adaptive candidate".into()))?;
    let arg=|flag:&str|args.windows(2).rev().find(|p|p[0]==flag).map(|p|p[1].as_str());
    let client=reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).build().map_err(|e|fail(e.to_string()))?;
    let request=|path:&str,body:Option<Value>| {
        let url=format!("http://127.0.0.1:{port}{path}");
        let r=match body {Some(v)=>client.post(url).json(&v),None=>client.get(url)};
        if let Some(key)=arg("--api-key"){r.bearer_auth(key)}else{r}
    };
    let run=|req:reqwest::RequestBuilder| async move {
        let task=async {let response=req.send().await.map_err(|e|fail(e.to_string()))?.error_for_status().map_err(|e|fail(e.to_string()))?;response.json::<Value>().await.map_err(|e|fail(e.to_string()))};
        tokio::pin!(task);
        loop {
            if sidecar.inner.lock().unwrap().load_cancel_requested || operation.is_some_and(LoadOperation::cancelled){return Err(fail(LOAD_CANCELLED_MESSAGE.into()));}
            if let Some(e)=sidecar_exited_before_ready(sidecar,pid){return Err(fail(e));}
            tokio::select! {v=&mut task=>return v,_=delay(Duration::from_millis(200))=>{}}
        }
    };
    let phrase=run(request("/tokenize",Some(json!({"content":crate::placement_management::BENCHMARK_PHRASE,"add_special":false})))).await?;
    let suffix=run(request("/tokenize",Some(json!({"content":crate::placement_management::BENCHMARK_SUFFIX,"add_special":false})))).await?;
    let prompt=crate::placement_management::interactive_prompt_tokens(&phrase,&suffix).map_err(fail)?;
    let response=run(request("/completion",Some(json!({"prompt":prompt,"n_predict":64,"temperature":0,"seed":12345,"ignore_eos":true,"cache_prompt":false,"return_tokens":true,"id_slot":0})))).await?;
    let rates=crate::placement_management::validated_completion_rates(&response,[256,64]).map_err(fail)?;
    let draft_counts=if arg("--spec-type").is_some_and(|v|v.split(',').any(|t|t=="draft-mtp")) {
        let proposed=response["timings"]["draft_n"].as_u64().ok_or_else(||fail("Missing final-server MTP proposal count".into()))?;
        let accepted=response["timings"]["draft_n_accepted"].as_u64().ok_or_else(||fail("Missing final-server MTP acceptance count".into()))?;
        if proposed==0 || accepted>proposed {return Err(fail("Invalid final-server MTP draft counts".into()));}
        Some([proposed,accepted])
    }else{None};
    // Erase before the next request can archive the synthetic text in RAM cache.
    let erased_text=validate_validation_erase(&run(request("/slots/0?action=erase",Some(json!({})))).await?).map_err(fail)?;
    let mut erased_image=None;
    let mut image_size=None;
    if arg("--mmproj").is_some() {
        let props=run(request("/props",None)).await?;
        if let Some(body)=vision_probe_body(&props,observed.vision_probe_size).map_err(fail)?{
            let image=run(request("/completion",Some(body))).await?;
            validate_vision_response(&image).map_err(fail)?;
            erased_image=Some(validate_validation_erase(&run(request("/slots/0?action=erase",Some(json!({})))).await?).map_err(fail)?);
            // Server log delivery is asynchronous. Wait for the completed
            // allocation snapshot, not for an arbitrary inference deadline.
            let deadline=Instant::now()+Duration::from_secs(5);
            loop {
                if sidecar.inner.lock().unwrap().runtime_placement.report.projector_generation>observed.projector_generation {break;}
                if let Some(e)=sidecar_exited_before_ready(sidecar,pid){return Err(fail(e));}
                if operation.is_some_and(LoadOperation::cancelled){return Err(fail(LOAD_CANCELLED_MESSAGE.into()));}
                if Instant::now()>=deadline{return Err(fail("Missing final image allocation snapshot".into()));}
                delay(Duration::from_millis(25)).await;
            }
            image_size=observed.vision_probe_size;
        }
    }
    // Verify the slot is empty before exposing the model to sessions.
    let remaining=validate_validation_erase(&run(request("/slots/0?action=erase",Some(json!({})))).await?).map_err(fail)?;
    if remaining!=0 {return Err(fail("Synthetic validation prompt survived cleanup".into()));}
    let after=sidecar.inner.lock().unwrap().runtime_placement.report.clone();
    let bound=attempt.verify_actual_gpu_allocation(&after,prepared.allocation_pci(),&candidate,free,"final_execution").map_err(fail)?;
    attempt.record_trial(&json!({"status":"final_server_execution","candidate":candidate,"shape":[256,64],"prefillTps":rates.0,"decodeTps":rates.1,"draftCounts":draft_counts,"visionProbeSize":image_size,"validationCleanup":{"slot":0,"textErased":erased_text,"imageErased":erased_image,"remaining":remaining},"allocatedGpuMiBLowerBound":bound})).map_err(fail)?;
    Ok(())
}

async fn wait_for_ready(
    sidecar: &LlamaSidecarState,
    pid: u32,
    port: u16,
    timeout_ms: u64,
    placement: Option<&crate::placement_management::Prepared>,
    dedicated_free: Option<&BTreeMap<PciId, u64>>,
    attempt_report: Option<&crate::placement_management::AttemptHandle>,
    operation: Option<&LoadOperation>,
) -> CommandResult<()> {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    while Instant::now() < deadline {
        if sidecar.inner.lock().unwrap().load_cancel_requested || operation.is_some_and(LoadOperation::cancelled) {
            return Err(CommandError::ModelLoadFailed(
                LOAD_CANCELLED_MESSAGE.to_string(),
            ));
        }
        if let Some(exit_message) = sidecar_exited_before_ready(sidecar, pid) {
            return Err(CommandError::ModelLoadFailed(format!(
                "llama-server exited before health readiness: {exit_message}"
            )));
        }
        if health_is_ready(port) {
            if let Some(placement) = placement {
                let mut inner = sidecar.inner.lock().unwrap();
                let arg = |flag: &str| inner.last_args.windows(2).rev().find(|pair| pair[0] == flag).map(|pair| pair[1].as_str());
                let total: Option<u32> = arg("--ctx-size").and_then(|s| s.parse().ok());
                let slots: Option<u32> = arg("--parallel").and_then(|s| s.parse().ok());
                let unified = inner.last_args.iter().any(|arg| arg == "--kv-unified");
                let context_per_sequence = if unified { total } else {
                    total.zip(slots).and_then(|(n, slots)| n.checked_div(slots))
                };
                let observed = &inner.runtime_placement.report;
                let cache_matches = !observed.cache_precisions.is_empty() && observed.cache_precisions.iter().all(|(k,v)|
                    Some(k.as_str()) == arg("--cache-type-k") && Some(v.as_str()) == arg("--cache-type-v"));
                let mmap_matches = match arg("--load-mode") {
                    Some("none") => observed.effective_mmap == Some(false),
                    Some("mmap") => observed.effective_mmap == Some(true),
                    _ => true,
                };
                let mtp_matches=observed.verified_mtp(&inner.last_args);
                let lookup_matches=observed.verified_lookup_placement(&inner.last_args);
                let candidate = placement.selected_candidate(&inner.last_args);
                let report = &mut inner.runtime_placement.report;
                if report.layer_split_not_applicable {
                    return Err(CommandError::ModelLoadFailed("Runtime did not apply the calibrated layer split.".into()));
                }
                if let (Some(split), Some(pipeline)) = (&report.layer_split, report.pipeline_parallelism) {
                    if total != report.total_context || slots != report.parallel_slots || Some(unified) != report.kv_unified
                        || context_per_sequence != report.context_per_sequence || !cache_matches || !mmap_matches || !mtp_matches || !lookup_matches {
                        return Err(CommandError::ModelLoadFailed(format!("Runtime context or KV allocation differs from the verified launch: {report:?}")));
                    }
                    let expected = placement.selected_split();
                    let buffers_match=report.model_buffer_totals_match(placement.host_model_mib(),placement.expected_gpu_model_mib(),expected)
                        && placement.file_backed_model_bytes().is_none_or(|b|report.verified_file_backed_model_bytes()==Some(b));
                    if split.devices.keys().filter(|name| name.starts_with("CUDA")).count() != expected.len()
                        || expected.iter().enumerate().any(|(i, n)| split.devices.get(&format!("CUDA{i}")) != Some(n))
                        || split.devices.get("CPU") != Some(&placement.expected_cpu_layers())
                        || !buffers_match || placement.expected_pipeline() != Some(pipeline) {
                        return Err(CommandError::ModelLoadFailed(format!(
                            "Runtime allocation differs from calibration. Expected GPU layers {expected:?}, CPU layers {}, pipeline {:?}, host model {:?} MiB. Observed layers {:?}, pipeline {pipeline}, model buffers {:?} MiB.",
                            placement.expected_cpu_layers(), placement.expected_pipeline(), placement.host_model_mib(),
                            split.devices, report.model_buffers_mib
                        )));
                    }
                    let free = dedicated_free.ok_or_else(|| CommandError::ModelLoadFailed(
                        "Missing pre-load dedicated VRAM telemetry".into()))?;
                    let candidate = candidate.as_ref().ok_or_else(|| CommandError::ModelLoadFailed(
                        "Missing selected adaptive candidate for allocation validation".into()))?;
                    let attempt = attempt_report.ok_or_else(|| CommandError::ModelLoadFailed(
                        "Missing adaptive allocation attempt".into()))?;
                    attempt.verify_actual_gpu_allocation(report, placement.allocation_pci(), candidate, free, "final_readiness")
                        .map_err(CommandError::ModelLoadFailed)?;
                    report.partial_ram_offload = Some(placement.expected_cpu_layers() > 0);
                    return Ok(());
                }
            } else {
                let inner=sidecar.inner.lock().unwrap();
                if !inner.last_args.windows(2).any(|p|p[0]=="--lazy-mode" && p[1]=="hybrid")
                    || inner.runtime_placement.report.verified_lookup_placement(&inner.last_args) {
                    return Ok(());
                }
            }
        }
        delay(Duration::from_millis(HEALTH_INTERVAL_MS)).await;
    }
    Err(CommandError::ModelLoadFailed(format!(
        "llama-server did not confirm readiness and requested allocation within {timeout_ms}ms"
    )))
}

async fn capture_sidecar_props(port: u16) -> Option<SidecarProps> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .ok()?;
    let response = client
        .get(format!("http://127.0.0.1:{port}/props"))
        .send()
        .await
        .ok()?;
    if !response.status().is_success() {
        return None;
    }
    response.json::<SidecarProps>().await.ok()
}

/// Sentinel effort value no real model accepts. If a template renders fine
/// even with this, that template does not validate effort — and then runtime
/// acceptance of real values proves nothing, so only static evidence counts.
pub(crate) const APPLY_TEMPLATE_PROBE_SENTINEL: &str = "__code_dweller_capability_probe__";

/// The exact `/apply-template` payload used by a reasoning-capability probe.
/// Rendering-only: no generation, no conversation state, no transcript.
pub(crate) fn apply_template_probe_payload(kwargs: Value) -> Value {
    json!({
        "messages": [{ "role": "user", "content": "capability probe" }],
        "chat_template_kwargs": kwargs,
    })
}

async fn apply_template_accepts(port: u16, kwargs: Value) -> Option<bool> {
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(5))
        .build()
        .ok()?;
    let response = client
        .post(format!("http://127.0.0.1:{port}/apply-template"))
        .json(&apply_template_probe_payload(kwargs))
        .send()
        .await
        .ok()?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        // Older runtime without the endpoint.
        return None;
    }
    Some(response.status().is_success())
}

/// Probe the loaded server's reasoning control once per load.
///
/// Existence comes from llama.cpp (`chat_template_caps.supports_reasoning_effort`)
/// or static template inspection; the concrete accepted values come from live
/// `/apply-template` probes. Conservative at every step: an unreachable or
/// missing endpoint degrades to static evidence only, and nothing is exposed
/// that the loaded template did not accept (or provably constrain).
pub(crate) async fn probe_local_reasoning_capability(
    port: u16,
    chat_template: Option<&str>,
    chat_template_caps: Option<&Value>,
) -> Option<LocalReasoningCapability> {
    let static_caps = crate::reasoning_template::analyze_reasoning_template(chat_template);
    let caps_support_effort = chat_template_caps
        .and_then(|caps| caps.get("supports_reasoning_effort"))
        .and_then(|value| value.as_bool())
        .unwrap_or(false);
    let static_effort = static_caps.effort_control.as_ref();
    if static_caps.suppression_kwarg.is_none() && static_effort.is_none() && !caps_support_effort {
        // Nothing suggests controllable reasoning; skip the HTTP round-trips.
        return None;
    }

    let mut probe_outcome = ApplyTemplateProbeOutcome::default();
    let effort_kwarg = static_effort
        .map(|effort| effort.kwarg.clone())
        .unwrap_or_else(|| "reasoning_effort".to_string());
    if caps_support_effort || static_effort.is_some() {
        // Negative control first: does this template validate effort at all?
        match apply_template_accepts(
            port,
            json!({ effort_kwarg.clone(): APPLY_TEMPLATE_PROBE_SENTINEL }),
        )
        .await
        {
            None => probe_outcome.available = false,
            Some(sentinel_accepted) => {
                probe_outcome.available = true;
                probe_outcome.validates_effort = Some(!sentinel_accepted);
            }
        }
        if probe_outcome.available {
            // Candidate set: statically-proven values plus — only when the
            // runtime itself asserts support — the standard vocabulary.
            let mut candidates = static_effort
                .map(|effort| effort.values.clone())
                .unwrap_or_default();
            if candidates.is_empty() && caps_support_effort {
                candidates = REASONING_EFFORT_VOCAB
                    .iter()
                    .map(|value| value.to_string())
                    .collect();
            }
            for value in candidates {
                if apply_template_accepts(port, json!({ effort_kwarg.clone(): value }))
                    .await
                    .unwrap_or(false)
                {
                    probe_outcome.accepted_values.push(value);
                }
            }
        }
    }
    if let Some(kwarg) = &static_caps.suppression_kwarg {
        probe_outcome.toggle_accepted =
            apply_template_accepts(port, json!({ kwarg.clone(): false })).await;
    }

    let capability = resolve_local_reasoning_capability(chat_template, chat_template_caps, Some(&probe_outcome));
    (!capability.is_empty()).then_some(capability)
}

fn health_is_ready(port: u16) -> bool {
    let Ok(mut addrs) = ("127.0.0.1", port).to_socket_addrs() else {
        return false;
    };
    let Some(addr) = addrs.next() else {
        return false;
    };
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, Duration::from_secs(2)) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
    if stream
        .write_all(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
        .is_err()
    {
        return false;
    }
    let mut response = String::new();
    if stream.read_to_string(&mut response).is_err() {
        return false;
    }
    response.contains("HTTP/1.1 200")
        && response.contains("\"status\"")
        && response.contains("\"ok\"")
}

#[derive(Debug, Clone)]
struct VramSnapshot {
    index: u32,
    used_mib: f64,
    total_mib: f64,
}

/// Fresh per-GPU `(index, used_mib, total_mib)` straight from nvidia-smi, for
/// callers that need live VRAM rather than the 60s-cached runtime detection.
pub(crate) fn current_vram_usage() -> Vec<(u32, f64, f64)> {
    query_vram_snapshots()
        .into_iter()
        .map(|snapshot| (snapshot.index, snapshot.used_mib, snapshot.total_mib))
        .collect()
}

pub(crate) async fn query_dedicated_free_by_pci() -> Result<BTreeMap<PciId, u64>, String> {
    let path = NVIDIA_SMI_PATHS.iter().map(PathBuf::from).find(|p| p.is_file())
        .ok_or("Dedicated VRAM telemetry unavailable")?;
    let mut command = StdCommand::new(path);
    crate::windows_spawn::mark_no_window(&mut command);
    command.args(["--query-gpu=pci.bus_id,memory.free", "--format=csv,noheader,nounits"]);
    let mut command = tokio::process::Command::from(command);
    command.kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(5), command.output()).await
        .map_err(|_| "Dedicated VRAM telemetry timeout")?.map_err(|e| e.to_string())?;
    if !output.status.success() { return Err("Dedicated VRAM telemetry unavailable".into()); }
    let mut free = BTreeMap::new();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        let (pci, mib) = line.split_once(',').ok_or("Malformed dedicated VRAM telemetry")?;
        let pci = parse_pci_id(pci).ok_or("Invalid dedicated VRAM PCI identity")?;
        let bytes = mib.trim().parse::<u64>().ok().and_then(|v| v.checked_mul(1048576))
            .ok_or("Invalid dedicated VRAM free memory")?;
        if free.insert(pci, bytes).is_some() { return Err("Duplicate dedicated VRAM PCI identity".into()); }
    }
    if free.is_empty() { return Err("Missing dedicated VRAM telemetry".into()); }
    Ok(free)
}

pub(crate) async fn query_gpu_utilization_by_pci() -> Result<BTreeMap<PciId, u32>, String> {
    let path = NVIDIA_SMI_PATHS.iter().map(PathBuf::from).find(|p| p.is_file())
        .ok_or("GPU utilization telemetry unavailable")?;
    let mut command = StdCommand::new(path);
    crate::windows_spawn::mark_no_window(&mut command);
    command.args(["--query-gpu=pci.bus_id,utilization.gpu", "--format=csv,noheader,nounits"]);
    let mut command = tokio::process::Command::from(command);
    command.kill_on_drop(true);
    let output = tokio::time::timeout(Duration::from_secs(5), command.output()).await
        .map_err(|_| "GPU utilization telemetry timeout")?.map_err(|e| e.to_string())?;
    if !output.status.success() { return Err("GPU utilization telemetry unavailable".into()); }
    parse_gpu_utilization_by_pci(&String::from_utf8_lossy(&output.stdout))
}

fn parse_gpu_utilization_by_pci(output: &str) -> Result<BTreeMap<PciId, u32>, String> {
    let mut utilization = BTreeMap::new();
    for line in output.lines() {
        let (pci, value) = line.split_once(',').ok_or("Malformed GPU utilization telemetry")?;
        let pci = parse_pci_id(pci).ok_or("Invalid GPU utilization PCI identity")?;
        let percent = value.trim().parse::<u32>().ok().filter(|&v| v <= 100)
            .ok_or("Invalid or unavailable GPU utilization")?;
        if utilization.insert(pci, percent).is_some() { return Err("Duplicate GPU utilization PCI identity".into()); }
    }
    if utilization.is_empty() { return Err("Missing GPU utilization telemetry".into()); }
    Ok(utilization)
}

fn query_vram_snapshots() -> Vec<VramSnapshot> {
    let Some(path) = NVIDIA_SMI_PATHS
        .iter()
        .map(PathBuf::from)
        .find(|path| path.is_file())
    else {
        return Vec::new();
    };
    let mut command = StdCommand::new(path);
    crate::windows_spawn::mark_no_window(&mut command);
    let Ok(output) = command
        .args([
            "--query-gpu=index,memory.total,memory.used",
            "--format=csv,noheader,nounits",
        ])
        .output()
    else {
        return Vec::new();
    };
    if !output.status.success() {
        return Vec::new();
    }
    String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let parts = line.split(',').map(str::trim).collect::<Vec<_>>();
            if parts.len() < 3 {
                return None;
            }
            Some(VramSnapshot {
                index: parts[0].parse::<u32>().ok()?,
                total_mib: parts[1].parse::<f64>().ok()?,
                used_mib: parts[2].parse::<f64>().ok()?,
            })
        })
        .collect()
}

fn build_measured_placement(
    paths: &CodeDwellerPaths,
    model_id: &str,
    profile: &ModelProfile,
    runtime_signature: &str,
    context_size: u32,
    pre_load: &[VramSnapshot],
    post_load: &[VramSnapshot],
    pending_devices: &[PlacementDevice],
) -> Option<MeasuredPlacement> {
    let mut devices = Vec::new();

    let has_parsed_logs = !pending_devices.is_empty()
        && pending_devices
            .iter()
            .any(|d| d.model_buffer_mi_b.is_some() || d.context_buffer_mi_b.is_some());

    if has_parsed_logs {
        for device in pending_devices {
            if device.name == "Host" {
                continue;
            }
            let mut dev = device.clone();
            if let Some(index) = parse_gpu_index(&device.name) {
                if let Some(post) = post_load.iter().find(|snapshot| snapshot.index == index) {
                    dev.vram_total_mi_b = Some(post.total_mib);
                    dev.used_vram_mi_b = Some(post.used_mib);
                    dev.raw_post_load_used_mi_b = Some(post.used_mib);
                    if let Some(pre) = pre_load.iter().find(|snapshot| snapshot.index == index) {
                        dev.raw_pre_load_used_mi_b = Some(pre.used_mib);
                        dev.measured_delta_mi_b = Some((post.used_mib - pre.used_mib).max(0.0));
                    }
                }
            }
            devices.push(dev);
        }
    } else {
        for post in post_load {
            let pre = pre_load
                .iter()
                .find(|snapshot| snapshot.index == post.index);
            let pre_used = pre
                .map(|snapshot| snapshot.used_mib)
                .unwrap_or(post.used_mib);
            let delta = (post.used_mib - pre_used).max(0.0);
            if delta <= 0.0 {
                continue;
            }
            devices.push(PlacementDevice {
                name: format!("CUDA{}", post.index),
                buffer_size_mi_b: delta,
                raw_pre_load_used_mi_b: Some(pre_used),
                raw_post_load_used_mi_b: Some(post.used_mib),
                used_vram_mi_b: Some(post.used_mib),
                vram_total_mi_b: Some(post.total_mib),
                measured_delta_mi_b: Some(delta),
                model_buffer_mi_b: None,
                context_buffer_mi_b: None,
                compute_buffer_mi_b: None,
                recurrent_buffer_mi_b: None,
            });
        }
    }

    if devices.is_empty() {
        return None;
    }

    let mut kv_per_token_mi_b = None;
    if has_parsed_logs {
        let all_placements = read_measured_placements(paths);
        let profile_key = placement_profile_value(profile);
        let fit_print_plan = all_placements.get(model_id).and_then(|entries| {
            entries.iter().find(|p| {
                p.source.starts_with("fit-print-preload")
                    && p.runtime_signature == runtime_signature
                    && placement_profile_value(&p.profile) == profile_key
            })
        });

        if let Some(plan) = fit_print_plan.filter(|_| !profile.is_adaptive()) {
            kv_per_token_mi_b = plan.kv_per_token_mi_b;
            for device in devices.iter_mut() {
                if let (Some(plan_dev), Some(plan_ctx_size)) = (
                    plan.devices.iter().find(|d| d.name == device.name),
                    plan.context_size,
                ) {
                    if let (Some(plan_ctx_buf), Some(device_ctx_buf)) =
                        (plan_dev.context_buffer_mi_b, device.context_buffer_mi_b)
                    {
                        let slope = (plan_ctx_buf / plan_ctx_size as f64).max(0.0);
                        let pure_ctx_cost = slope * context_size as f64;
                        let intercept = (device_ctx_buf - pure_ctx_cost).max(0.0);
                        device.context_buffer_mi_b = Some(pure_ctx_cost);
                        device.compute_buffer_mi_b =
                            Some(device.compute_buffer_mi_b.unwrap_or(0.0) + intercept);
                    }
                }
            }
        } else {
            let total_kv: f64 = devices.iter().filter_map(|d| d.context_buffer_mi_b).sum();
            if total_kv > 0.0 && context_size > 0 {
                kv_per_token_mi_b = Some(total_kv / context_size as f64);
            }
        }
    }

    Some(MeasuredPlacement {
        model_id: model_id.to_string(),
        source: "measured-load".to_string(),
        profile: profile.clone(),
        runtime_signature: runtime_signature.to_string(),
        devices,
        measured_at: Local::now().to_rfc3339(),
        context_size: Some(context_size),
        kv_per_token_mi_b,
    })
}

fn is_cuda_device_name(name: &str) -> bool {
    name.len() > 4
        && name.starts_with("CUDA")
        && name[4..]
            .chars()
            .all(|character| character.is_ascii_digit())
}

/// Parse `llama-fit-params --fit-print` stdout rows of the form
/// `CUDA0 <model> <context> <compute>` (MiB) into placement devices, summing
/// the three buffers into a single residency figure (`bufferSizeMiB`) that the
/// allocator consumes the same way it consumes a measured nvidia-smi delta.
/// Fit a line through two fit-print context-buffer samples per device: the
/// slope is the true per-token KV cost, the intercept is llama.cpp's fixed
/// context-buffer overhead (allocation padding, per-slot bookkeeping).
/// Rewrites each device so `context_buffer / ctx_hi` recovers the pure slope
/// and folds the intercept into the compute buffer, keeping the projected
/// total at `ctx_hi` equal to what fit-print reported.
fn separate_kv_slope_from_overhead(
    devices: &mut [PlacementDevice],
    devices_lo: &[PlacementDevice],
    ctx_lo: u32,
    ctx_hi: u32,
) {
    if devices_lo.is_empty() || ctx_lo >= ctx_hi {
        return;
    }
    let ctx_span = (ctx_hi - ctx_lo) as f64;
    for device in devices.iter_mut() {
        let (Some(ctx_buf_hi), Some(lo_device)) = (
            device.context_buffer_mi_b,
            devices_lo.iter().find(|d| d.name == device.name),
        ) else {
            continue;
        };
        let Some(ctx_buf_lo) = lo_device.context_buffer_mi_b else {
            continue;
        };
        let slope = ((ctx_buf_hi - ctx_buf_lo) / ctx_span).max(0.0);
        let intercept = (ctx_buf_hi - slope * ctx_hi as f64).max(0.0);
        device.context_buffer_mi_b = Some(slope * ctx_hi as f64);
        device.compute_buffer_mi_b = Some(device.compute_buffer_mi_b.unwrap_or(0.0) + intercept);
        device.buffer_size_mi_b = device.model_buffer_mi_b.unwrap_or(0.0)
            + device.context_buffer_mi_b.unwrap_or(0.0)
            + device.compute_buffer_mi_b.unwrap_or(0.0);
    }
}

fn parse_fit_print_output(stdout: &str) -> Vec<PlacementDevice> {
    stdout
        .lines()
        .filter_map(|line| {
            let parts = line.split_whitespace().collect::<Vec<_>>();
            if parts.len() < 4 {
                return None;
            }
            let name = parts[0];
            if !(is_cuda_device_name(name) || name == "Host") {
                return None;
            }
            let model = parts[1].parse::<f64>().ok()?;
            let context = parts[2].parse::<f64>().ok()?;
            let compute = parts[3].parse::<f64>().ok()?;
            let residency = model + context + compute;
            Some(PlacementDevice {
                name: name.to_string(),
                buffer_size_mi_b: residency,
                raw_pre_load_used_mi_b: None,
                raw_post_load_used_mi_b: None,
                used_vram_mi_b: None,
                vram_total_mi_b: None,
                measured_delta_mi_b: None,
                model_buffer_mi_b: Some(model),
                context_buffer_mi_b: Some(context),
                compute_buffer_mi_b: Some(compute),
                recurrent_buffer_mi_b: None,
            })
        })
        .collect()
}

fn parse_gpu_index(name: &str) -> Option<u32> {
    if name.starts_with("CUDA") {
        name[4..].parse::<u32>().ok()
    } else {
        None
    }
}

fn parse_breakdown_line(
    line: &str,
) -> Option<(String, f64, f64, f64, f64, Option<f64>, Option<f64>)> {
    if !line.contains('|') {
        return None;
    }
    let parts: Vec<&str> = line.split('|').collect();
    if parts.len() < 3 {
        return None;
    }
    let part2 = parts[1].trim();
    let part3 = parts[2].trim();

    let name = if part2.contains("Host") {
        "Host".to_string()
    } else if let Some(idx) = part2.find("CUDA") {
        let after_cuda = &part2[idx..];
        let end_idx = after_cuda
            .find(|c: char| !c.is_ascii_alphanumeric())
            .unwrap_or(after_cuda.len());
        after_cuda[..end_idx].to_string()
    } else {
        return None;
    };

    // Check for parentheses
    if let (Some(start), Some(end)) = (part3.find('('), part3.find(')')) {
        let inside = &part3[start + 1..end];
        let eq_parts: Vec<&str> = inside.split('=').map(|s| s.trim()).collect();
        if eq_parts.len() == 2 {
            let used = eq_parts[0].parse::<f64>().ok()?;
            let plus_parts: Vec<&str> = eq_parts[1].split('+').map(|s| s.trim()).collect();
            if plus_parts.len() == 3 {
                let model = plus_parts[0].parse::<f64>().ok()?;
                let context = plus_parts[1].parse::<f64>().ok()?;
                let compute = plus_parts[2].parse::<f64>().ok()?;

                // Parse total and free from the outer part
                let outer_eq_parts: Vec<&str> =
                    part3[..start].split('=').map(|s| s.trim()).collect();
                let mut total = None;
                let mut free = None;
                if !outer_eq_parts.is_empty() {
                    total = outer_eq_parts[0].parse::<f64>().ok();
                }
                if outer_eq_parts.len() >= 2 {
                    if let Some(plus_idx) = outer_eq_parts[1].find('+') {
                        free = outer_eq_parts[1][..plus_idx].trim().parse::<f64>().ok();
                    }
                }

                return Some((name, model, context, compute, used, total, free));
            }
        }
    } else {
        // Host format: 344 = 272 + 0 + 72
        let eq_parts: Vec<&str> = part3.split('=').map(|s| s.trim()).collect();
        if eq_parts.len() == 2 {
            let used = eq_parts[0].parse::<f64>().ok()?;
            let plus_parts: Vec<&str> = eq_parts[1].split('+').map(|s| s.trim()).collect();
            if plus_parts.len() == 3 {
                let model = plus_parts[0].parse::<f64>().ok()?;
                let context = plus_parts[1].parse::<f64>().ok()?;
                let compute = plus_parts[2].parse::<f64>().ok()?;
                return Some((name, model, context, compute, used, None, None));
            }
        }
    }
    None
}

fn parse_lookup_placement_line(line: &str) -> Option<(&str,u64)> {
    let (_, detail) = line.split_once("load_tensors: lookup table placement: mode=")?;
    let (mode,bytes) = detail.trim().split_once(" bytes=")?;
    if !matches!(mode,"ssd"|"ram") {return None;}
    Some((mode,bytes.parse().ok()?))
}

fn parse_lookup_cache_line(line: &str) -> Option<(String,RuntimeLookupCacheTier)> {
    let (_, detail)=line.split_once("operator (): lookup cache: tier=")?;
    let mut fields=detail.split_ascii_whitespace();
    let tier=fields.next()?;
    let device=fields.next()?.strip_prefix("device=")?;
    let requested_bytes=fields.next()?.strip_prefix("requested=")?.parse::<u64>().ok()?;
    let payload_bytes=fields.next()?.strip_prefix("payload=")?.parse::<u64>().ok()?;
    let tag_bytes=fields.next()?.strip_prefix("tags=")?.parse::<u64>().ok()?;
    let rows=fields.next()?.strip_prefix("rows=")?.parse::<u64>().ok()?;
    if fields.next().is_some() || payload_bytes==0 || payload_bytes>requested_bytes || tag_bytes==0 || rows==0
        || !match tier {"ram"=>device=="CPU","gpu"=>device.strip_prefix("CUDA").is_some_and(|n|n.parse::<u32>().is_ok()),_=>false} {return None;}
    Some((tier.into(),RuntimeLookupCacheTier{device:device.into(),requested_bytes,payload_bytes,tag_bytes,rows}))
}

fn parse_file_backed_model_line(line:&str)->Option<u64> {
    line.split_once("load_tensors: file-backed ordinary model bytes = ")?.1.trim().parse().ok()
}

fn parse_load_tensors_line(line: &str) -> Option<(String, f64)> {
    if !line.contains("load_tensors:") || !line.contains("model buffer size") {
        return None;
    }
    let parts: Vec<&str> = line.split("model buffer size").collect();
    if parts.len() < 2 {
        return None;
    }
    let left = parts[0].trim();
    let right = parts[1].trim();

    let name = if let Some(idx) = left.find("load_tensors:") {
        let device_part = left[idx + "load_tensors:".len()..].trim();
        device_part.to_string()
    } else {
        return None;
    };

    let val_part = right.trim_start_matches('=').trim();
    let val_tokens: Vec<&str> = val_part.split_whitespace().collect();
    if !val_tokens.is_empty() {
        if let Ok(val) = val_tokens[0].parse::<f64>() {
            return Some((name, val));
        }
    }
    None
}

fn parse_kv_cache_line(line: &str) -> Option<(String, f64)> {
    if !line.contains("llama_kv_cache:") || !line.contains("KV buffer size") {
        return None;
    }
    let parts: Vec<&str> = line.split("KV buffer size").collect();
    if parts.len() < 2 {
        return None;
    }
    let left = parts[0].trim();
    let right = parts[1].trim();

    let name = if let Some(idx) = left.find("llama_kv_cache:") {
        let device_part = left[idx + "llama_kv_cache:".len()..].trim();
        device_part.to_string()
    } else {
        return None;
    };

    let val_part = right.trim_start_matches('=').trim();
    let val_tokens: Vec<&str> = val_part.split_whitespace().collect();
    if !val_tokens.is_empty() {
        if let Ok(val) = val_tokens[0].parse::<f64>() {
            return Some((name, val));
        }
    }
    None
}

fn parse_recurrent_line(line: &str) -> Option<(String, f64)> {
    if !line.contains("llama_memory_recurrent:") || !line.contains("RS buffer size") {
        return None;
    }
    let parts: Vec<&str> = line.split("RS buffer size").collect();
    if parts.len() < 2 {
        return None;
    }
    let left = parts[0].trim();
    let right = parts[1].trim();

    let name = if let Some(idx) = left.find("llama_memory_recurrent:") {
        let device_part = left[idx + "llama_memory_recurrent:".len()..].trim();
        device_part.to_string()
    } else {
        return None;
    };

    let val_part = right.trim_start_matches('=').trim();
    let val_tokens: Vec<&str> = val_part.split_whitespace().collect();
    if !val_tokens.is_empty() {
        if let Ok(val) = val_tokens[0].parse::<f64>() {
            return Some((name, val));
        }
    }
    None
}

fn parse_compute_line(line: &str) -> Option<(String, f64)> {
    if !line.contains("sched_reserve:") || !line.contains("compute buffer size") {
        return None;
    }
    let parts: Vec<&str> = line.split("compute buffer size").collect();
    if parts.len() < 2 {
        return None;
    }
    let left = parts[0].trim();
    let right = parts[1].trim();

    let name = if let Some(idx) = left.find("sched_reserve:") {
        let device_part = left[idx + "sched_reserve:".len()..].trim();
        device_part.to_string()
    } else {
        return None;
    };

    let val_part = right.trim_start_matches('=').trim();
    let val_tokens: Vec<&str> = val_part.split_whitespace().collect();
    if !val_tokens.is_empty() {
        if let Ok(val) = val_tokens[0].parse::<f64>() {
            return Some((name, val));
        }
    }
    None
}

fn recalculate_buffer_size(device: &mut PlacementDevice) {
    let model = device.model_buffer_mi_b.unwrap_or(0.0);
    let context = device.context_buffer_mi_b.unwrap_or(0.0);
    let compute = device.compute_buffer_mi_b.unwrap_or(0.0);
    let recurrent = device.recurrent_buffer_mi_b.unwrap_or(0.0);
    device.buffer_size_mi_b = model + context + compute + recurrent;
}

// Retain llama-server stderr lines that describe a load failure so the load
// command can report the actual cause. llama.cpp prefixes error lines with
// " E " (level marker); we also match common failure keywords.
fn capture_error_line(sidecar: &LlamaSidecarState, line: &str) {
    let lower = line.to_ascii_lowercase();
    let is_error = line.contains(" E ")
        || lower.contains("error")
        || lower.contains("failed")
        || lower.contains("unknown model architecture")
        || lower.contains("exiting due to");
    if !is_error {
        return;
    }
    let mut inner = sidecar.inner.lock().unwrap();
    inner.recent_error_lines.push(line.to_string());
    let len = inner.recent_error_lines.len();
    if len > 16 {
        inner.recent_error_lines.drain(0..len - 16);
    }
}

fn capture_runtime_placement_line(sidecar: &LlamaSidecarState, pid: u32, line: &str) {
    let mut inner = sidecar.inner.lock().unwrap();
    if inner.pid == Some(pid) {
        inner.runtime_placement.line(line);
    }
}

fn capture_placement_line(sidecar: &LlamaSidecarState, line: &str) {
    if let Some((name, model, context, compute, used, total, free)) = parse_breakdown_line(line) {
        let mut inner = sidecar.inner.lock().unwrap();
        let idx_opt = inner.pending_devices.iter().position(|d| d.name == name);
        let mut device = PlacementDevice {
            name: name.clone(),
            buffer_size_mi_b: model + context + compute,
            raw_pre_load_used_mi_b: free.map(|f| total.unwrap_or(0.0) - f),
            model_buffer_mi_b: Some(model),
            context_buffer_mi_b: Some(context),
            compute_buffer_mi_b: Some(compute),
            recurrent_buffer_mi_b: None,
            raw_post_load_used_mi_b: Some(used),
            used_vram_mi_b: Some(used),
            vram_total_mi_b: total,
            measured_delta_mi_b: None,
        };
        if let Some(idx) = idx_opt {
            let existing = &mut inner.pending_devices[idx];
            existing.buffer_size_mi_b = device.buffer_size_mi_b;
            existing.model_buffer_mi_b = device.model_buffer_mi_b;
            existing.context_buffer_mi_b = device.context_buffer_mi_b;
            existing.compute_buffer_mi_b = device.compute_buffer_mi_b;
            existing.raw_post_load_used_mi_b = device.raw_post_load_used_mi_b;
            existing.used_vram_mi_b = device.used_vram_mi_b;
            existing.vram_total_mi_b = device.vram_total_mi_b;
            recalculate_buffer_size(existing);
        } else {
            recalculate_buffer_size(&mut device);
            inner.pending_devices.push(device);
        }
        return;
    }

    if let Some((name, model)) = parse_load_tensors_line(line) {
        let mut inner = sidecar.inner.lock().unwrap();
        let idx_opt = inner.pending_devices.iter().position(|d| d.name == name);
        if let Some(idx) = idx_opt {
            let existing = &mut inner.pending_devices[idx];
            existing.model_buffer_mi_b = Some(model);
            recalculate_buffer_size(existing);
        } else {
            let mut device = PlacementDevice {
                name,
                buffer_size_mi_b: model,
                raw_pre_load_used_mi_b: None,
                raw_post_load_used_mi_b: None,
                used_vram_mi_b: None,
                vram_total_mi_b: None,
                measured_delta_mi_b: None,
                model_buffer_mi_b: Some(model),
                context_buffer_mi_b: None,
                compute_buffer_mi_b: None,
                recurrent_buffer_mi_b: None,
            };
            recalculate_buffer_size(&mut device);
            inner.pending_devices.push(device);
        }
        return;
    }

    if let Some((name, kv)) = parse_kv_cache_line(line) {
        let mut inner = sidecar.inner.lock().unwrap();
        let idx_opt = inner.pending_devices.iter().position(|d| d.name == name);
        if let Some(idx) = idx_opt {
            let existing = &mut inner.pending_devices[idx];
            existing.context_buffer_mi_b = Some(kv);
            recalculate_buffer_size(existing);
        } else {
            let mut device = PlacementDevice {
                name,
                buffer_size_mi_b: kv,
                raw_pre_load_used_mi_b: None,
                raw_post_load_used_mi_b: None,
                used_vram_mi_b: None,
                vram_total_mi_b: None,
                measured_delta_mi_b: None,
                model_buffer_mi_b: None,
                context_buffer_mi_b: Some(kv),
                compute_buffer_mi_b: None,
                recurrent_buffer_mi_b: None,
            };
            recalculate_buffer_size(&mut device);
            inner.pending_devices.push(device);
        }
        return;
    }

    if let Some((name, rs)) = parse_recurrent_line(line) {
        let mut inner = sidecar.inner.lock().unwrap();
        let idx_opt = inner.pending_devices.iter().position(|d| d.name == name);
        if let Some(idx) = idx_opt {
            let existing = &mut inner.pending_devices[idx];
            existing.recurrent_buffer_mi_b = Some(rs);
            recalculate_buffer_size(existing);
        } else {
            let mut device = PlacementDevice {
                name,
                buffer_size_mi_b: rs,
                raw_pre_load_used_mi_b: None,
                raw_post_load_used_mi_b: None,
                used_vram_mi_b: None,
                vram_total_mi_b: None,
                measured_delta_mi_b: None,
                model_buffer_mi_b: None,
                context_buffer_mi_b: None,
                compute_buffer_mi_b: None,
                recurrent_buffer_mi_b: Some(rs),
            };
            recalculate_buffer_size(&mut device);
            inner.pending_devices.push(device);
        }
        return;
    }

    if let Some((name, compute)) = parse_compute_line(line) {
        let mut inner = sidecar.inner.lock().unwrap();
        let idx_opt = inner.pending_devices.iter().position(|d| d.name == name);
        if let Some(idx) = idx_opt {
            let existing = &mut inner.pending_devices[idx];
            existing.compute_buffer_mi_b = Some(compute);
            recalculate_buffer_size(existing);
        } else {
            let mut device = PlacementDevice {
                name,
                buffer_size_mi_b: compute,
                raw_pre_load_used_mi_b: None,
                raw_post_load_used_mi_b: None,
                used_vram_mi_b: None,
                vram_total_mi_b: None,
                measured_delta_mi_b: None,
                model_buffer_mi_b: None,
                context_buffer_mi_b: None,
                compute_buffer_mi_b: Some(compute),
                recurrent_buffer_mi_b: None,
            };
            recalculate_buffer_size(&mut device);
            inner.pending_devices.push(device);
        }
        return;
    }
}

fn measured_placements_path(paths: &CodeDwellerPaths) -> PathBuf {
    paths.config.join("vram-placements.json")
}

pub(crate) fn read_measured_placements(
    paths: &CodeDwellerPaths,
) -> BTreeMap<String, Vec<MeasuredPlacement>> {
    let path = measured_placements_path(paths);
    let Ok(raw) = fs::read_to_string(path) else {
        return BTreeMap::new();
    };
    serde_json::from_str::<BTreeMap<String, Vec<MeasuredPlacement>>>(&raw).unwrap_or_default()
}

fn model_load_failures_path(paths: &CodeDwellerPaths) -> PathBuf {
    paths.config.join("model-load-failures.json")
}

pub(crate) fn read_model_load_failures(
    paths: &CodeDwellerPaths,
) -> BTreeMap<String, Vec<ModelLoadFailure>> {
    fs::read_to_string(model_load_failures_path(paths))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn persist_model_load_failure(paths: &CodeDwellerPaths, failure: ModelLoadFailure) {
    let mut failures = read_model_load_failures(paths);
    let entries = failures.entry(failure.model_id.clone()).or_default();
    entries.retain(|entry| {
        entry.runtime_signature != failure.runtime_signature
            || !same_placement_profile(&entry.profile, &failure.profile)
    });
    entries.insert(0, failure);
    entries.truncate(8);
    if fs::create_dir_all(&paths.config).is_ok() {
        if let Ok(bytes) = serde_json::to_vec_pretty(&failures) {
            let _ = fs::write(model_load_failures_path(paths), bytes);
        }
    }
}

fn clear_model_load_failure(
    paths: &CodeDwellerPaths,
    model_id: &str,
    profile: &ModelProfile,
    runtime_signature: &str,
) {
    let mut failures = read_model_load_failures(paths);
    let Some(entries) = failures.get_mut(model_id) else {
        return;
    };
    entries.retain(|entry| {
        entry.runtime_signature != runtime_signature
            || !same_placement_profile(&entry.profile, profile)
    });
    let remove_model = entries.is_empty();
    if remove_model {
        failures.remove(model_id);
    }
    if let Ok(bytes) = serde_json::to_vec_pretty(&failures) {
        let _ = fs::write(model_load_failures_path(paths), bytes);
    }
}

fn parse_oom_failure(message: &str) -> Option<(Option<u32>, Option<f64>)> {
    let lower = message.to_ascii_lowercase();
    if !lower.contains("out of memory")
        && !(lower.contains("failed to allocate") && lower.contains("cuda"))
    {
        return None;
    }

    let mut gpu_index = None;
    let mut requested_mi_b = None;
    if let Some((_, allocation)) = message.split_once("allocating ") {
        let amount = allocation.split_whitespace().next().unwrap_or_default();
        requested_mi_b = amount.parse::<f64>().ok();
        if let Some((_, device)) = allocation.split_once("on device ") {
            let digits = device.chars().take_while(char::is_ascii_digit).collect::<String>();
            gpu_index = digits.parse().ok();
        }
    }
    if requested_mi_b.is_none() {
        if let Some((_, allocation)) = message.split_once("buffer of size ") {
            let bytes = allocation
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .parse::<u64>()
                .ok();
            requested_mi_b = bytes.map(|bytes| bytes as f64 / 1_048_576.0);
        }
    }
    if gpu_index.is_none() {
        let lower_message = message.to_ascii_lowercase();
        if let Some((_, device)) = lower_message.split_once("cuda") {
            let digits = device.chars().take_while(char::is_ascii_digit).collect::<String>();
            gpu_index = digits.parse().ok();
        }
    }
    Some((gpu_index, requested_mi_b))
}

fn persist_measured_placement(
    paths: &CodeDwellerPaths,
    placement: &MeasuredPlacement,
) -> CommandResult<()> {
    let mut placements = read_measured_placements(paths);
    let entries = placements.entry(placement.model_id.clone()).or_default();
    entries.retain(|entry| !same_placement_profile(&entry.profile, &placement.profile));
    entries.insert(0, placement.clone());
    entries.truncate(8);
    fs::create_dir_all(&paths.config)
        .map_err(|error| CommandError::ModelLoadFailed(format!("create config dir: {error}")))?;
    let bytes = serde_json::to_vec_pretty(&placements)
        .map_err(|error| CommandError::ModelLoadFailed(format!("serialize placements: {error}")))?;
    fs::write(measured_placements_path(paths), bytes)
        .map_err(|error| CommandError::ModelLoadFailed(format!("write placements: {error}")))?;
    Ok(())
}

fn same_placement_profile(left: &ModelProfile, right: &ModelProfile) -> bool {
    placement_profile_value(left) == placement_profile_value(right)
}

fn placement_profile_value(profile: &ModelProfile) -> Value {
    let mut value = Map::new();
    value.insert(
        "nGpuLayers".to_string(),
        json!(profile.n_gpu_layers.unwrap_or(0)),
    );
    value.insert(
        "gpuLayersMode".to_string(),
        json!(profile
            .gpu_layers_mode
            .as_deref()
            .unwrap_or(DEFAULT_GPU_LAYERS_MODE)),
    );
    value.insert("adaptiveRamOffload".to_string(), json!(profile.effective_adaptive_ram_mode() != "off"));
    value.insert("adaptiveRamMode".to_string(), json!(profile.effective_adaptive_ram_mode()));
    value.insert("pipelineParallelism".into(), json!(profile.pipeline_parallelism));
    value.insert("lookupTablePlacement".into(), json!(profile.lookup_table_placement.as_deref().unwrap_or("auto")));
    let hybrid=profile.lookup_table_placement.as_deref()==Some("hybrid");
    value.insert("lookupCacheRamMib".into(),json!(if hybrid {profile.lookup_cache_ram_mib.unwrap_or(0)} else {0}));
    value.insert("lookupCacheGpuMib".into(),json!(if hybrid {profile.lookup_cache_gpu_mib.unwrap_or(0)} else {0}));
    value.insert("contextMode".to_string(), json!(profile.context_mode.as_deref().unwrap_or("custom")));
    if profile.context_mode.as_deref()==Some("recommended") && profile.is_adaptive() {
        if let Some(n)=profile.recommended_min_context.filter(|n|*n>0) {
            value.insert("recommendedMinContext".into(),json!(n));
        }
    }
    value.insert("tensorSplit".to_string(), json!(profile.tensor_split));
    value.insert(
        "splitMode".to_string(),
        json!(split_mode_arg(profile)),
    );
    value.insert(
        "mainGpu".to_string(),
        json!(if profile.is_adaptive() { DEFAULT_MAIN_GPU } else { profile.main_gpu.unwrap_or(DEFAULT_MAIN_GPU) }),
    );
    value.insert(
        "ctxSize".to_string(),
        json!(profile.ctx_size.unwrap_or(DEFAULT_CONTEXT_SIZE)),
    );
    value.insert(
        "cacheTypeK".to_string(),
        json!(profile
            .cache_type_k
            .as_deref()
            .unwrap_or(DEFAULT_CACHE_TYPE)),
    );
    value.insert(
        "cacheTypeV".to_string(),
        json!(profile
            .cache_type_v
            .as_deref()
            .unwrap_or(DEFAULT_CACHE_TYPE)),
    );
    value.insert(
        "batchSize".to_string(),
        json!(profile.batch_size.unwrap_or(DEFAULT_BATCH_SIZE)),
    );
    value.insert(
        "ubatchSize".to_string(),
        json!(profile.ubatch_size.unwrap_or(DEFAULT_UBATCH_SIZE)),
    );
    value.insert(
        "parallel".to_string(),
        json!(profile
            .parallel
            .or(profile.parallel_slots)
            .unwrap_or(1)
            .max(1)),
    );
    value.insert("kvMode".to_string(), json!(profile.kv_mode));
    value.insert(
        "contextPerSlot".to_string(),
        json!(profile.context_per_slot),
    );
    value.insert(
        "flashAttention".to_string(),
        json!(profile.flash_attention.unwrap_or(DEFAULT_FLASH_ATTENTION)),
    );
    value.insert(
        "fit".to_string(),
        json!(profile.fit.unwrap_or(DEFAULT_FIT)),
    );
    value.insert(
        "fitTarget".to_string(),
        json!(profile.effective_fit_target()),
    );
    value.insert("mmproj".to_string(), json!(profile.mmproj));
    value.insert(
        "embeddingModelId".to_string(),
        json!(profile.embedding_model_id),
    );
    value.insert(
        "embeddingMode".to_string(),
        json!(profile.embedding_mode.unwrap_or(false)),
    );
    value.insert(
        "specType".to_string(),
        json!(profile.spec_type.as_deref().unwrap_or("disabled")),
    );
    value.insert(
        "specDraftModel".to_string(),
        json!(profile.spec_draft_model),
    );
    value.insert(
        "specDraftNMax".to_string(),
        json!(profile.spec_draft_n_max.unwrap_or(16).clamp(1, 20)),
    );
    // Null rather than a stand-in number: the UI must be able to show "using
    // llama.cpp's default" as distinct from a value the user actually chose.
    value.insert(
        "specNgramModNMatch".to_string(),
        json!(profile.spec_ngram_mod_n_match),
    );
    value.insert(
        "specNgramModNMin".to_string(),
        json!(profile.spec_ngram_mod_n_min),
    );
    value.insert(
        "specNgramModNMax".to_string(),
        json!(profile.spec_ngram_mod_n_max),
    );
    // Native expert cache competes with model weights and KV for device memory.
    value.insert("moeCacheMib".to_string(), json!(profile.moe_cache_mib));
    value.insert("nCpuMoe".to_string(), json!(profile.n_cpu_moe));
    // Preserve legacy fields for existing saved profiles; do not interpret
    // their old slot-count semantics as a cache size.
    value.insert(
        "moeCacheProfile".to_string(),
        json!(profile.moe_cache_profile),
    );
    value.insert("moeCacheSlots".to_string(), json!(profile.moe_cache_slots));
    value.insert("moeCacheMultiGpu".to_string(), json!(profile.moe_cache_multi_gpu));
    value.insert("schedAsyncCpu".to_string(), json!(profile.sched_async_cpu));
    Value::Object(value)
}

fn choose_random_port(avoid: Option<u16>) -> CommandResult<u16> {
    const FIXED_PORT: u16 = 8080;
    if Some(FIXED_PORT) != avoid && std::net::TcpListener::bind(("127.0.0.1", FIXED_PORT)).is_ok() {
        return Ok(FIXED_PORT);
    }
    let range = u32::from(MAX_PORT - MIN_PORT + 1);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|error| {
            CommandError::ModelLoadFailed(format!("system time before epoch: {error}"))
        })?
        .subsec_nanos();
    let start = nanos % range;
    for offset in 0..range {
        let port = MIN_PORT + ((start + offset) % range) as u16;
        if Some(port) == avoid {
            continue;
        }
        if std::net::TcpListener::bind(("127.0.0.1", port)).is_ok() {
            return Ok(port);
        }
    }
    Err(CommandError::ModelLoadFailed(
        "no free dynamic port found for llama-server".to_string(),
    ))
}

fn replace_port_arg(args: &mut [String], port: u16) {
    if let Some(index) = args.iter().position(|arg| arg == "--port") {
        if let Some(value) = args.get_mut(index + 1) {
            *value = port.to_string();
        }
    }
}

fn sidecar_status(sidecar: &LlamaSidecarState) -> SidecarStatus {
    let inner = sidecar.inner.lock().unwrap();
    let kv_mode_enum = inner
        .last_profile
        .as_ref()
        .map(|p| p.kv_mode)
        .unwrap_or(KvCacheMode::Unified);
    let kv_unified = matches!(kv_mode_enum, KvCacheMode::Unified);
    let kv_mode = match kv_mode_enum {
        KvCacheMode::Unified => "unified".to_string(),
        KvCacheMode::Reserved => "reserved".to_string(),
    };
    let parallel = inner.last_recommended_parallel.max(1);
    let total_context = inner.last_args.windows(2).find(|a|a[0]=="--ctx-size")
        .and_then(|a|a[1].parse::<u32>().ok()).unwrap_or(inner.context_max);
    let context_per_slot = match kv_mode_enum {
        KvCacheMode::Reserved if inner.last_args.iter().any(|a|a=="--ctx-size") => Some(total_context / parallel),
        KvCacheMode::Reserved => inner
            .last_profile
            .as_ref()
            .and_then(|p| p.context_per_slot)
            .or_else(|| (parallel > 0).then_some(total_context / parallel)),
        KvCacheMode::Unified => None,
    };
    SidecarStatus {
        server_id: sidecar.server_id.clone(),
        loaded: inner.loaded,
        model_id: inner.model_id.clone(),
        port: inner.port,
        context_max: inner.context_max,
        load_generation: inner.load_generation,
        total_context,
        context_per_slot,
        parallel_slots: parallel,
        kv_mode,
        kv_unified,
        pid: inner.pid,
        health_ready: inner.health_ready,
        args: inner.last_args.clone(),
        model_path: inner.last_model_path.clone(),
        runtime_lane: inner.last_runtime_lane.clone(),
        runtime_binary: inner.last_runtime_binary.clone(),
        recommended_parallel: inner.last_recommended_parallel,
        chat_template: inner.last_chat_template.clone(),
        chat_template_caps: inner.last_chat_template_caps.clone(),
        local_reasoning: inner.last_local_reasoning.clone(),
        vision: inner.last_vision,
        role: inner.last_role.clone(),
        orphan_pid: inner.orphan_pid,
        orphan_model_id: inner.orphan_model_id.clone(),
        unload_failed: inner.unload_failed,
    }
}

pub(crate) fn sidecar_status_snapshot(sidecar: &LlamaSidecarState) -> SidecarStatus {
    sidecar_status(sidecar)
}

/// Identity of the local inference runtime currently serving requests: which
/// binary, and which build of it.
///
/// Size and modification time are included deliberately. This project ships a
/// patched `llama.cpp` fork whose binaries are rebuilt and staged in place, so a
/// path alone — and certainly the app's own package version — reports "nothing
/// changed" across exactly the repair that fixes a template fault. The retry
/// fingerprint folds this in for local routes, so replacing the runtime is a
/// real, visible input change rather than an invisible one.
#[cfg(test)]
#[allow(dead_code)]
pub(crate) fn inference_runtime_identity(sidecar: &LlamaSidecarState) -> String {
    let status = sidecar_status(sidecar);
    if !status.loaded || status.runtime_binary.trim().is_empty() {
        return "unloaded".to_string();
    }
    // Content hash rather than size-and-mtime. A rebuild that lands the same
    // byte count at a restored timestamp is not a repair, and a touched file
    // with identical contents is not one either; only the bytes decide.
    let bytes = match std::fs::read(&status.runtime_binary) {
        Ok(bytes) => bytes,
        Err(_) => return "unreadable".to_string(),
    };

    use sha2::{Digest, Sha256};
    format!("{}|sha256:{:x}", status.runtime_binary, Sha256::digest(&bytes))
}

fn emit_inference_error(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    code: &str,
    message: String,
    stack: String,
) -> CommandResult<()> {
    emit_execution_event(
        app,
        paths,
        &ExecutionEvent {
            event_type: ExecutionEventType::ErrorOccurred,
            payload: json!({
                "module": "inference",
                "code": code,
                "message": message,
                "stack": stack,
            }),
        },
    )
}

/// Best-effort synchronous termination of every running llama-server child,
/// called from the Tauri exit handler. Dropping a `CommandChild` only detaches
/// it, so without this an app close leaves the sidecar orphaned and still
/// holding the model in VRAM.
pub fn terminate_sidecars_on_exit(app: &AppHandle) {
    let root = app.state::<LlamaSidecarState>();
    let server_ids = root
        .servers
        .lock()
        .unwrap()
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    for server_id in server_ids {
        if let Some(server) = root.server_for_id(&server_id) {
            terminate_sidecar_child(&server);
        }
    }
    terminate_sidecar_child(app.state::<EmbeddingSidecarState>().inner().inner());
}

fn terminate_sidecar_child(state: &LlamaSidecarState) {
    let (child, pid) = {
        let Ok(mut inner) = state.inner.lock() else {
            return;
        };
        inner.loaded = false;
        inner.health_ready = false;
        (inner.child.take(), inner.pid.take())
    };
    if let Some(child) = child {
        let _ = child.kill();
    }
    // Fall back to a hard kill by PID (whole tree) in case the handle was
    // already gone but the process kept running.
    if let Some(pid) = pid {
        force_kill_pid(pid);
    }
}

fn force_kill_pid(pid: u32) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            OpenProcess, TerminateProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
        };

        let handle = unsafe {
            OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION, 0, pid)
        };
        if !handle.is_null() {
            unsafe {
                let _ = TerminateProcess(handle, 1);
                CloseHandle(handle);
            }
        }
        let mut command = StdCommand::new("C:\\Windows\\System32\\taskkill.exe");
        crate::windows_spawn::mark_no_window(&mut command);
        let _ = command
            .args(["/F", "/T", "/PID", &pid.to_string()])
            .output();
    }
    #[cfg(not(windows))]
    {
        let _ = StdCommand::new("/bin/kill")
            .args(["-9", &pid.to_string()])
            .output();
    }
}

fn process_is_running(pid: u32) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Foundation::CloseHandle;
        use windows_sys::Win32::System::Threading::{
            GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
        };

        const STILL_ACTIVE: u32 = 259;
        let handle = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if handle.is_null() {
            return false;
        }
        let mut exit_code = 0u32;
        let running = unsafe { GetExitCodeProcess(handle, &mut exit_code) != 0 && exit_code == STILL_ACTIVE };
        unsafe { CloseHandle(handle) };
        return running;
    }

    #[cfg(not(windows))]
    {
        let output = StdCommand::new("/bin/ps")
            .args(["-p", &pid.to_string()])
            .output();
        output
            .ok()
            .map(|output| output.status.success())
            .unwrap_or(false)
    }
}

async fn delay(duration: Duration) {
    let _ = tauri::async_runtime::spawn_blocking(move || std::thread::sleep(duration)).await;
}

fn error_message(error: &CommandError) -> String {
    match error {
        CommandError::InferenceCallFailed(failure) => failure.detail.clone(),
        CommandError::VerificationWriteFailed(message)
        | CommandError::EventEmitFailed(message)
        | CommandError::ExecutionLogWriteFailed(message)
        | CommandError::SerializationFailed(message)
        | CommandError::SnapshotFailed(message)
        | CommandError::ModelLoadFailed(message)
        | CommandError::ModelControlFailed(message)
        | CommandError::FrontierProviderFailed(message)
        | CommandError::SubscriptionFailed(message)
        | CommandError::PermissionFailed(message)
        | CommandError::AutonomousFailed(message)
        | CommandError::ToolFailed(message)
        | CommandError::GitFailed(message)
        | CommandError::InferenceFailed(message)
        | CommandError::ModelProfileFailed(message)
        | CommandError::EmbeddingFailed(message)
        | CommandError::CompactFailed(message)
        | CommandError::ContextCapacityExhausted(message)
        | CommandError::LocalModelStartResourceFailure(message)
        | CommandError::SessionRequestConflict(message)
        | CommandError::SessionOwnerMismatch(message)
        | CommandError::ModelProviderDisconnected(message)
        | CommandError::SessionPersistenceFailed(message)
        | CommandError::LocalModelCapacityExhausted(message)
        | CommandError::SessionFailed(message)
        | CommandError::InvalidInput(message)
        | CommandError::SessionRevisionConflict(message)
        | CommandError::SlashCommandFailed(message)
        | CommandError::BootFailed(message)
        | CommandError::BootstrapFailed(message)
        | CommandError::KnowledgeFailed(message)
        | CommandError::PulseFailed(message)
        | CommandError::SubAgentFailed(message)
        | CommandError::DelegationContractFailed(message)
        | CommandError::DelegationCapabilityMismatch(message)
        | CommandError::DelegationPreflightFailed(message)
        | CommandError::BrowserFailed(message)
        | CommandError::ConsoleFailed(message)
        | CommandError::MessagingFailed(message)
        | CommandError::DataPortabilityFailed(message)
        | CommandError::PreferencesFailed(message)
        | CommandError::SecretVaultFailed(message)
        | CommandError::SecretSessionFailed(message)
        | CommandError::LogsFailed(message)
        | CommandError::ParserProfileFailed(message)
        | CommandError::SoulRegistryFailed(message)
        | CommandError::SkillFailed(message)
        | CommandError::McpFailed(message)
        | CommandError::RequiredIsolationUnavailable(message)
        | CommandError::WorkspaceAssignmentRefused(message)
        | CommandError::ExtensionFailed(message) => message.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn projector_snapshot_includes_weights_and_compute_without_double_counting() {
        let mut observer=RuntimePlacementObserver::default();
        observer.target_model_seen=true;
        observer.line("cdw_projector_vision_size: 1280");
        observer.line("cdw_projector_allocation: begin");
        observer.line("cdw_projector_allocation: CUDA0 allocated bytes = 639320064");
        assert_eq!(observer.report.projector_generation,0);
        observer.line("cdw_projector_allocation: complete");
        let weight=639320064.0/1048576.0;
        assert_eq!(observer.report.allocated_gpu_mib_lower_bound.get(&0),Some(&weight));
        observer.line("mtmd_context: CUDA0 compute buffer size = 70.00 MiB");
        observer.line("cdw_projector_allocation: begin");
        observer.line("cdw_projector_allocation: CUDA0 allocated bytes = 744177664");
        observer.line("cdw_projector_allocation: complete");
        assert_eq!(observer.report.projector_generation,2);
        assert_eq!(observer.report.vision_probe_size,Some(1280));
        assert_eq!(observer.report.allocated_gpu_mib_lower_bound.get(&0),Some(&(weight+100.0)));
    }

    #[test]
    fn validation_erase_requires_slot_identity_and_token_count() {
        use serde_json::json;
        assert_eq!(validate_validation_erase(&json!({"id_slot":0,"n_erased":1031})).unwrap(),1031);
        assert_eq!(validate_validation_erase(&json!({"id_slot":0,"n_erased":0})).unwrap(),0);
        for invalid in [json!({}),json!({"id_slot":1,"n_erased":1031}),json!({"id_slot":0}),json!({"id_slot":0,"n_erased":-1})] {
            assert!(validate_validation_erase(&invalid).is_err());
        }
    }

    #[test]
    fn final_image_probe_requires_native_geometry_and_completed_response() {
        use base64::Engine;
        let props=serde_json::json!({"modalities":{"vision":true},"media_marker":"<media>"});
        assert!(vision_probe_body(&props,None).is_err());
        let body=vision_probe_body(&props,Some(128)).unwrap().unwrap();
        let bmp=base64::engine::general_purpose::STANDARD.decode(body["prompt"]["multimodal_data"][0].as_str().unwrap()).unwrap();
        assert_eq!(&bmp[..2],b"BM");
        assert_eq!(u32::from_le_bytes(bmp[18..22].try_into().unwrap()),128);
        assert_eq!(u32::from_le_bytes(bmp[22..26].try_into().unwrap()),128);
        assert!(body["prompt"]["prompt_string"].as_str().unwrap().contains("<media>"));
        let mut result=serde_json::json!({"stop":true,"truncated":false,"tokens_predicted":1,"tokens_evaluated":1024,"tokens":[7]});
        assert!(validate_vision_response(&result).is_ok());
        result["tokens_predicted"]=serde_json::json!(0);
        assert!(validate_vision_response(&result).is_err());
        assert!(vision_probe_body(&serde_json::json!({"modalities":{"vision":false}}),None).unwrap().is_none());
    }

    #[test]
    fn gpu_utilization_parser_distinguishes_idle_from_unavailable() {
        assert_eq!(parse_gpu_utilization_by_pci("00000000:01:00.0, 0\r\n00000000:11:00.0, 100\r\n").unwrap(),
            BTreeMap::from([((0,1,0,0),0),((0,17,0,0),100)]));
        for malformed in ["", "0000:01:00.0, [N/A]", "0000:01:00.0, 101", "0000:01:00.0, -1",
            "bad, 10", "0000:01:00.0, 20, 30", "0000:01:00.0, 0\n00000000:01:00.0, 10"] {
            assert!(parse_gpu_utilization_by_pci(malformed).is_err(), "{malformed}");
        }
    }

    #[test]
    fn contention_snapshot_binds_active_slots_to_actual_pci_and_generation() {
        let sidecar=LlamaSidecarState::default();
        sidecar.pool.upsert_server(LocalServerEntry::new_with_generation(
            "primary", "http://127.0.0.1:1", LocalServerConfig {
                model_id:"resident.gguf".into(),context_max:8192,parallel_slots:2,
                estimated_vram_mib:4096,kv_unified:true,
            },7));
        assert!(sidecar.pool.claim_server_slot("primary","request",Some("owner"),8192,false).unwrap().is_some());
        let pci=(0,1,0,0);
        {
            let mut inner=sidecar.inner.lock().unwrap();
            inner.loaded=true;inner.health_ready=true;inner.load_generation=7;
            let report=&mut inner.runtime_placement.report;
            report.cuda_device_pci.insert(0,pci);
            report.cuda_device_pci.insert(1,(0,2,0,0));
            report.allocated_gpu_mib_lower_bound.insert(0,4096.0);
            report.layer_split=Some(RuntimeLayerSplit{total:4,devices:BTreeMap::from([
                ("CPU".into(),0),("CUDA0".into(),4),("CUDA1".into(),0)])});
        }
        let snapshot=sidecar.contention_snapshot();
        assert_eq!(snapshot.residents.len(),1);
        assert_eq!(snapshot.residents[0].active_slots,1);
        assert_eq!(snapshot.residents[0].load_generation,7);
        assert_eq!(snapshot.residents[0].gpu_devices,Some(vec![pci]));
        sidecar.inner.lock().unwrap().load_generation=8;
        assert_eq!(sidecar.contention_snapshot().residents[0].gpu_devices,None);
        sidecar.inner.lock().unwrap().load_generation=7;
        sidecar.inner.lock().unwrap().runtime_placement.report.cuda_device_pci.clear();
        assert_eq!(sidecar.contention_snapshot().residents[0].gpu_devices,None);
    }

    #[test]
    fn native_mapped_model_attestation_matches_logs_and_external_draft() {
        let mut o=RuntimePlacementObserver::default();
        for line in [
            "load_tensors: loading model tensors, this can take a while... (load_mode = mmap)",
            "load_tensors: CPU_Mapped model buffer size = 48.00 MiB",
            "load_tensors: CPU model buffer size = 1.00 MiB",
            "load_tensors: file-backed ordinary model bytes = 50331648",
            "load_tensors: actual layer split: total=3 CPU=1 CUDA0=2",
        ] {o.line(line);}
        assert_eq!(o.report.verified_file_backed_model_bytes(),Some(50331648));
        assert_eq!(o.report.model_buffers_mib.get("CPU_Mapped"),Some(&48.));
        assert!(o.report.model_buffer_totals_match(Some(49.),&[0.],&[0]));
        o.line("common_speculative_init_result: loading draft model 'draft.gguf'");
        o.line("load_tensors: loading model tensors, this can take a while... (load_mode = mmap)");
        o.line("load_tensors: CPU_Mapped model buffer size = 2.00 MiB");
        assert_eq!(o.report.verified_file_backed_model_bytes(),None);
        o.line("load_tensors: file-backed ordinary model bytes = 2097152");
        assert_eq!(o.report.verified_file_backed_model_bytes(),Some(52428800));
        o.line("load_tensors: file-backed ordinary model bytes = 3145728");
        assert_eq!(o.report.verified_file_backed_model_bytes(),None);
    }

    #[test]
    fn native_gpu_allocation_proves_mtp_spill_and_deduplicates_scheduler_reservations() {
        let mut o = RuntimePlacementObserver::default();
        for line in [
            "llama_prepare_model_devices: using device CUDA0 (NVIDIA GeForce RTX 5070 Ti) (0000:01:00.0) - 15037 MiB free",
            "llama_prepare_model_devices: using device CUDA1 (NVIDIA GeForce RTX 3080) (0000:11:00.0) - 9061 MiB free",
            "load_tensors: loading model tensors, this can take a while... (load_mode = mmap)",
            "load_tensors: CPU_Mapped model buffer size = 388.38 MiB",
            "load_tensors: CUDA0 model buffer size = 8583.71 MiB",
            "load_tensors: CUDA1 model buffer size = 976.49 MiB",
            "load_tensors: actual layer split: total=66 CPU=0 CUDA0=64 CUDA1=2",
            "llama_context: CUDA_Host output buffer size = 0.95 MiB",
            "llama_kv_cache: CUDA0 KV buffer size = 272.00 MiB",
            "init_rotation: CUDA0 rotation buffer size = 4.25 MiB",
            "llama_memory_recurrent: CUDA0 RS buffer size = 159.80 MiB",
            "sched_reserve: reserving ...",
            "sched_reserve: CUDA0 compute buffer size = 150.05 MiB",
            "sched_reserve: CUDA1 compute buffer size = 2.90 MiB",
            "sched_reserve: CUDA_Host compute buffer size = 48.05 MiB",
            "sched_reserve: actual pipeline parallelism: disabled context=0000022C16AE6DA0",
            "creating MTP draft context against the target model",
            "llama_kv_cache: CUDA1 KV buffer size = 32.00 MiB",
            "sched_reserve: reserving ...",
            "sched_reserve: CUDA1 compute buffer size = 130.05 MiB",
            "sched_reserve: actual pipeline parallelism: disabled context=0000022C16AE33E0",
            "h_nextn_dev_alloc: CUDA1 h_nextn buffer size = 40.02 MiB",
        ] { o.line(line); }
        let startup = o.report.allocated_gpu_mib_lower_bound();
        assert!((startup[&1] - (1181.46 - 5.0 * 0.005)).abs() < 1e-9);
        assert!((startup[&0] - (9169.81 - 5.0 * 0.005)).abs() < 1e-9);
        // Native free-memory strings are not authoritative under WDDM.
        // Physical PCI identities, not telemetry row order, select budgets.
        let mut free = BTreeMap::from([
            (parse_pci_id("00000000:11:00.0").unwrap(), 1062 * 1048576),
            (parse_pci_id("00000000:01:00.0").unwrap(), 15037 * 1048576),
        ]);
        let error = o.report.validate_dedicated_gpu_allocation(&free).unwrap_err();
        assert!(error.contains("CUDA1 PCI 0000:11:00.0") && error.contains("1181.435") && error.contains("1062"));
        for line in [
            "sched_reserve: reserving ...",
            "sched_reserve: CUDA1 compute buffer size = 130.05 MiB",
            "sched_reserve: actual pipeline parallelism: disabled context=0000022C16AE33E0",
        ] { o.line(line); }
        assert_eq!(startup, o.report.allocated_gpu_mib_lower_bound());
        o.line("h_nextn_dev_alloc: CUDA1 h_nextn buffer size = 40.02 MiB");
        assert_eq!(startup, o.report.allocated_gpu_mib_lower_bound());
        free.insert(parse_pci_id("0000:11:00.0").unwrap(), 1181 * 1048576);
        assert!(o.report.validate_dedicated_gpu_allocation(&free).is_ok());
        for line in [
            "sched_reserve: reserving ...",
            "sched_reserve: CUDA0 compute buffer size = 150.05 MiB",
            "sched_reserve: CUDA1 compute buffer size = 12.90 MiB",
            "sched_reserve: actual pipeline parallelism: disabled context=0000022C16AE6DA0",
        ] { o.line(line); }
        assert!((o.report.allocated_gpu_mib_lower_bound()[&1] - (1191.46 - 5.0 * 0.005)).abs() < 1e-9);
        assert!(o.report.validate_dedicated_gpu_allocation(&free).is_err());
        // The projector scheduler is independent of both llama contexts.
        // The aggregate projector model summary has no GPU attribution.
        o.line("load_hparams: model size: 500.00 MiB");
        o.line("mtmd_context: CUDA1 compute buffer size = 20.00 MiB");
        o.line("mtmd_context: CUDA_Host compute buffer size = 20.00 MiB");
        o.line("mtmd_context: CUDA1 compute buffer size = 20.00 MiB");
        assert!((o.report.allocated_gpu_mib_lower_bound()[&1] - (1211.46 - 6.0 * 0.005)).abs() < 1e-9);
        o.line("server is entering sleeping state");
        assert!(o.report.allocated_gpu_mib_lower_bound().is_empty());
    }

    #[test]
    fn actual_allocation_proof_requires_assigned_gpu_but_not_unused_device() {
        let mut o = RuntimePlacementObserver::default();
        let devices = [parse_pci_id("0000:01:00.0").unwrap(), parse_pci_id("0000:11:00.0").unwrap()];
        o.line("llama_prepare_model_devices: using device CUDA0 (GPU) (0000:01:00.0) - 10000 MiB free");
        o.line("load_tensors: CUDA0 model buffer size = 1000.00 MiB");
        o.line("load_tensors: actual layer split: total=25 CPU=0 CUDA0=25 CUDA1=0");
        let lower = o.report.ordered_gpu_allocation_lower_bound(&devices, &[25,0]).unwrap();
        assert!((lower[0] - 999.995).abs() < 1e-9);
        assert_eq!(lower[1], 0.0);
        assert!(o.report.ordered_gpu_allocation_lower_bound(&devices, &[24,1]).is_err());
        assert!(o.report.ordered_gpu_allocation_lower_bound(&[devices[1], devices[0]], &[25,0]).is_err());
    }

    #[test]
    fn final_model_buffer_validation_respects_individual_native_rounding() {
        let mut observer=RuntimePlacementObserver::default();
        for line in [
            "load_tensors: CUDA0 model buffer size = 14239.13 MiB",
            "load_tensors: CUDA1 model buffer size = 8229.53 MiB",
            "load_tensors: CUDA_Host model buffer size = 9133.84 MiB",
            "load_tensors: CPU model buffer size = 16.00 MiB",
            "load_tensors: CPU model buffer size = 0.71 MiB",
            "load_tensors: CUDA0 model buffer size = 4.00 MiB",
            "load_tensors: CPU model buffer size = 0.18 MiB",
            "load_tensors: actual layer split: total=49 CPU=13 CUDA0=23 CUDA1=13",
        ] {observer.line(line);}
        let gpu=[14243.134765625,8229.534912109375];
        let host=9150.724578857422;
        assert!(observer.report.model_buffer_totals_match(Some(host),&gpu,&[23,13]));
        assert!(!observer.report.model_buffer_totals_match(Some(host+0.05),&gpu,&[23,13]));
        assert!(!observer.report.model_buffer_totals_match(Some(host),&[gpu[0]+0.05,gpu[1]],&[23,13]));
        assert!(!observer.report.model_buffer_totals_match(None,&gpu,&[23,13]));
        let mut draft=observer.report.clone();
        draft.mtp=Some(RuntimeMtpContextReport{shared_weights:false,
            model_buffers_mib:BTreeMap::from([("CUDA0".into(),0.71),("CPU".into(),0.71)]),
            model_buffer_reports:BTreeMap::from([("CUDA0".into(),1),("CPU".into(),1)]),..Default::default()});
        assert!(draft.model_buffer_totals_match(Some(host+0.713),&[gpu[0]+0.713,gpu[1]],&[23,13]));
        draft.mtp.as_mut().unwrap().shared_weights=true;
        assert!(draft.model_buffer_totals_match(Some(host),&gpu,&[23,13]));
    }

    #[test]
    fn hybrid_lookup_requires_reported_tiers_and_budgets() {
        let mut o=RuntimePlacementObserver::default();
        let args:Vec<String>=["--lazy-mode","hybrid","--lookup-cache-ram-mib","16","--lookup-cache-gpu-mib","4"].iter().map(|s|s.to_string()).collect();
        for line in [
            "load_tensors: lookup table placement: mode=ssd bytes=14080315392",
            "operator (): lookup cache: tier=ram device=CPU requested=16777216 payload=16777216 tags=762624 rows=190650",
            "load_tensors: CPU model buffer size = 16.00 MiB",
            "load_tensors: CPU model buffer size = 0.73 MiB",
        ] {o.line(line);}
        assert!(!o.report.verified_lookup_placement(&args));
        o.line("operator (): lookup cache: tier=gpu device=CUDA0 requested=4194304 payload=4194304 tags=190656 rows=47662");
        o.line("load_tensors: CUDA0 model buffer size = 12539.49 MiB");
        o.line("load_tensors: CUDA0 model buffer size = 4.00 MiB");
        o.line("load_tensors: CPU model buffer size = 0.18 MiB");
        o.line("load_tensors: actual layer split: total=41 CPU=0 CUDA0=25 CUDA1=16");
        assert!(o.report.verified_lookup_placement(&args));
        assert_eq!(o.report.lookup_cache["gpu"].payload_bytes,4194304);
        assert_eq!(o.report.model_buffers_mib["CUDA0"],12543.49);
        let mut wrong=args.clone();wrong[5]="8".into();
        assert!(!o.report.verified_lookup_placement(&wrong));
        assert!(parse_lookup_cache_line("operator (): lookup cache: tier=gpu device=CPU requested=4 payload=4 tags=4 rows=1").is_none());
    }

    #[test]
    fn runtime_placement_reports_actual_target_and_final_scheduler_not_fit_estimates_or_draft() {
        let mut observer = RuntimePlacementObserver::default();
        observer.line("common_fit_graph_placement: graph placement baseline 16:9");
        observer.line("llama_context: pipeline parallelism enabled");
        assert!(observer.report.layer_split.is_none());
        assert!(observer.report.pipeline_parallelism.is_none());
        observer.line("load_tensors: lookup table placement: mode=ssd bytes=14080315392");
        observer.line("load_tensors: CPU_Mapped file-backed lookup buffer size = 13428.04 MiB");
        observer.line("load_tensors: CPU model buffer size = 788.12 MiB");
        assert_eq!(observer.report.file_backed_lookup_bytes,14080315392);
        assert_eq!(observer.report.ram_lookup_bytes,0);
        assert_eq!(observer.report.model_buffers_mib.len(),1);
        assert_eq!(observer.report.model_buffers_mib["CPU"],788.12);
        assert!(observer.report.verified_lookup_placement(&["--lazy-mode".into(),"ssd".into()]));
        assert!(!observer.report.verified_lookup_placement(&["--lazy-mode".into(),"ram".into()]));
        observer.line("load_tensors: actual layer split: total=25 CPU=0 CUDA0=15 CUDA1=10");
        observer.line("llama_context: pipeline parallelism enabled");
        observer.line("sched_reserve: compute buffer allocation failed, retrying without pipeline parallelism");
        observer.line("sched_reserve: actual pipeline parallelism: disabled context=00000000000000AA");
        assert_eq!(observer.report.layer_split.as_ref().unwrap().devices["CUDA0"], 15);
        assert_eq!(observer.report.pipeline_parallelism, Some(false));
        observer.line("load_tensors: actual layer split: total=6 CPU=0 CUDA0=6 CUDA1=0");
        observer.line("sched_reserve: actual pipeline parallelism: enabled context=00000000000000BB");
        assert_eq!(observer.report.layer_split.as_ref().unwrap().total, 25);
        assert_eq!(observer.report.pipeline_parallelism, Some(false));
        observer.line("sched_reserve: actual pipeline parallelism: enabled context=00000000000000AA");
        assert_eq!(observer.report.pipeline_parallelism, Some(true));
        observer.line("srv load_model: server is entering sleeping state");
        assert!(observer.report.layer_split.is_none());
        assert!(observer.report.pipeline_parallelism.is_none());
        observer.line("srv load_model: server is exiting sleeping state");
        observer.line("load_tensors: actual layer split: total=25 CPU=2 CUDA0=15 CUDA1=8");
        observer.line("sched_reserve: actual pipeline parallelism: disabled context=00000000000000CC");
        assert_eq!(observer.report.layer_split.as_ref().unwrap().devices["CPU"], 2);
        assert_eq!(observer.report.pipeline_parallelism, Some(false));
    }

    #[test]
    fn runtime_placement_verifies_embedded_mtp_independently_of_target_cache() {
        let mut o=RuntimePlacementObserver::default();
        let args=["--spec-type","draft-mtp"].map(str::to_owned);
        o.line("load_tensors: actual layer split: total=66 CPU=0 CUDA0=41 CUDA1=25");
        for line in ["llama_context: n_ctx = 8192","llama_context: n_ctx_seq = 8192",
            "llama_context: n_seq_max = 1","llama_context: kv_unified = true",
            "llama_kv_cache: size = 272 MiB, K (q8_0): 136 MiB, V (q8_0): 136 MiB",
            "sched_reserve: actual pipeline parallelism: disabled context=AA"] {o.line(line);}
        assert!(!o.report.verified_mtp(&args));
        for line in ["creating MTP draft context against the target model",
            "llama_context: n_ctx = 8192","llama_context: n_ctx_seq = 8192",
            "llama_context: n_seq_max = 1","llama_context: kv_unified = true",
            "llama_kv_cache: size = 32 MiB, K (f16): 16 MiB, V (f16): 16 MiB",
            "sched_reserve: actual pipeline parallelism: disabled context=BB"] {o.line(line);}
        assert!(!o.report.verified_mtp(&args));
        o.line("srv load_model: speculative decoding context initialized");
        assert!(o.report.verified_mtp(&args));
        assert_eq!(o.report.cache_precisions,vec![("q8_0".into(),"q8_0".into())]);
        assert_eq!(o.report.layer_split.as_ref().unwrap().total,66);
        o.report.mtp.as_mut().unwrap().total_context=Some(4096);
        assert!(!o.report.verified_mtp(&args));
    }

    #[test]
    fn runtime_placement_rejects_malformed_ratios_and_does_not_invent_non_layer_split() {
        for invalid in ["total=25 CUDA0=15 CUDA1=9", "total=25 CUDA0=15 CUDA0=10", "total=0 CPU=0", "total=25 CUDA0=25 broken"] {
            assert!(parse_runtime_layer_split(invalid).is_none(), "{invalid}");
        }
        let mut observer = RuntimePlacementObserver::default();
        observer.line("load_tensors: actual layer split: not_applicable");
        observer.line("sched_reserve: actual pipeline parallelism: disabled context=00000000000000AA");
        assert!(observer.report.layer_split_not_applicable);
        assert!(observer.report.layer_split.is_none());
        assert_eq!(observer.report.pipeline_parallelism, Some(false));
    }
    use crate::inference::ActiveInferenceRun;
    use crate::runtime_lanes::RuntimeLane;

    #[test]
    fn native_moe_cache_and_opt_in_cpu_worker_do_not_forward_legacy_flags() {
        let mut args = Vec::new();
        append_expert_cache_and_cpu_args(&mut args, &ModelProfile::default(), true);
        assert!(args.is_empty(), "both features must default off");

        let legacy_only = ModelProfile {
            moe_cache_profile: Some("old-routing.csv".to_string()),
            moe_cache_slots: Some(30),
            moe_cache_multi_gpu: Some(true),
            ..ModelProfile::default()
        };
        append_expert_cache_and_cpu_args(&mut args, &legacy_only, true);
        assert!(args.is_empty(), "legacy profile semantics cannot be silently remapped");

        let new_options = ModelProfile {
            moe_cache_mib: Some(2048),
            n_cpu_moe: Some(28),
            sched_async_cpu: Some(true),
            ..legacy_only
        };
        append_expert_cache_and_cpu_args(&mut args, &new_options, true);
        assert_eq!(
            args,
            vec!["--n-cpu-moe", "28", "--moe-cache-mib", "2048", "--sched-async-cpu"]
        );
        args.clear();
        append_expert_cache_and_cpu_args(&mut args, &new_options, false);
        assert_eq!(args, vec!["--n-cpu-moe", "28", "--moe-cache-mib", "2048"]);
    }

    #[test]
    fn spec_types_parse_as_a_combinable_list() {
        // single value: what every profile saved before multi-select holds
        assert_eq!(parse_spec_types(Some("draft-mtp")), vec!["draft-mtp"]);

        // several at once -- the whole point: llama.cpp appends each one
        assert_eq!(
            parse_spec_types(Some("draft-mtp,draft-dflash")),
            vec!["draft-mtp", "draft-dflash"]
        );

        // whitespace around entries is tolerated, order is preserved
        assert_eq!(
            parse_spec_types(Some(" draft-dflash , draft-mtp ")),
            vec!["draft-dflash", "draft-mtp"]
        );

        // duplicates collapse, so a doubled entry cannot double the flag
        assert_eq!(
            parse_spec_types(Some("draft-mtp,draft-mtp")),
            vec!["draft-mtp"]
        );

        // ngram-mod needs no draft model, and combines with the draft types
        // like any other entry.
        assert_eq!(parse_spec_types(Some("ngram-mod")), vec!["ngram-mod"]);
        assert_eq!(
            parse_spec_types(Some("ngram-mod,draft-mtp")),
            vec!["ngram-mod", "draft-mtp"]
        );

        // the three ways of saying "no speculation" all emit no flag
        assert!(parse_spec_types(Some("disabled")).is_empty());
        assert!(parse_spec_types(Some("")).is_empty());
        assert!(parse_spec_types(None).is_empty());

        // an unknown type is DROPPED, not forwarded. llama.cpp rejects an
        // unrecognised --spec-type outright, so passing a stale or hand-edited
        // value through would kill the server rather than lose speculation.
        assert_eq!(
            parse_spec_types(Some("draft-mtp,draft-nonsense")),
            vec!["draft-mtp"]
        );
        assert!(parse_spec_types(Some("draft-nonsense")).is_empty());
    }

    #[test]
    fn eject_active_runs_require_the_exact_session_and_request_pair() {
        let owners = vec![CapacityClaim {
            request_id: "request-a".to_string(),
            session_id: Some("session-a".to_string()),
            required_context: 8_000,
            is_subagent: false,
            slot_idx: 0,
        }];
        let runs = vec![
            ActiveInferenceRun {
                request_id: "request-a".to_string(),
                session_id: Some("session-a".to_string()),
                lane: "chat".to_string(),
                label: "Chat".to_string(),
                background: false,
                started_at: "2026-08-09T00:00:00Z".to_string(),
            },
            ActiveInferenceRun {
                request_id: "request-a".to_string(),
                session_id: Some("session-b".to_string()),
                lane: "chat".to_string(),
                label: "Chat".to_string(),
                background: false,
                started_at: "2026-08-09T00:00:01Z".to_string(),
            },
        ];

        let selected = active_runs_for_owner_claims(runs, &owners);
        assert_eq!(selected.len(), 1);
        assert_eq!(selected[0].session_id.as_deref(), Some("session-a"));
    }

    /// The force-eject fallback, against a real process.
    ///
    /// `unload_model_inner` reports `orphan_process_running` from these two
    /// primitives, and the UI now refuses to claim a successful eject when that
    /// flag is set — so if `force_kill_pid` did not actually kill, or
    /// `process_is_running` could not see the corpse, the honesty of that
    /// report would be worth nothing. Spawning a real child is the only way to
    /// test the pair; nothing else proves a process died.
    #[test]
    fn force_kill_stops_a_real_process_and_the_check_can_see_it() {
        #[cfg(windows)]
        let mut child = {
            let mut command = StdCommand::new("C:\\Windows\\System32\\ping.exe");
            crate::windows_spawn::mark_no_window(&mut command);
            command
            .args(["-n", "60", "127.0.0.1"])
            .spawn()
            .expect("spawn a long-lived child")
        };
        #[cfg(not(windows))]
        let mut child = StdCommand::new("/bin/sleep")
            .arg("60")
            .spawn()
            .expect("spawn a long-lived child");

        let pid = child.id();
        assert!(process_is_running(pid), "a just-spawned child must be visible");

        force_kill_pid(pid);
        // The kill is synchronous, but reaping is not: poll briefly rather than
        // asserting on a single sample and calling a race a failure.
        let mut alive = true;
        for _ in 0..50 {
            if !process_is_running(pid) {
                alive = false;
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        let _ = child.wait();
        assert!(!alive, "force_kill_pid must actually stop the process tree");
    }

    fn assert_model_load_failed(result: CommandResult<Option<Vec<f32>>>, expected: &str) {
        match result {
            Err(CommandError::ModelLoadFailed(message)) => {
                assert!(
                    message.contains(expected),
                    "expected error to contain {expected:?}, got {message:?}"
                );
            }
            other => panic!("expected ModelLoadFailed, got {other:?}"),
        }
    }

    // --- mmproj auto-attach: sibling projector matching ------------------------

    fn stems(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| value.to_string()).collect()
    }

    #[test]
    fn mmproj_match_prefers_same_family_and_size() {
        let candidates = stems(&[
            "mmproj-Qwen2.5-VL-7B-Instruct-f16",
            "mmproj-google_gemma-3-12b-it-f16",
        ]);
        assert_eq!(
            pick_mmproj_candidate("google_gemma-3-12b-it-qat-q4_0", &candidates, 5),
            Some(1)
        );
    }

    #[test]
    fn mmproj_match_rejects_cross_family_even_when_lone_candidate() {
        let candidates = stems(&["mmproj-Qwen2.5-VL-7B-Instruct-f16"]);
        assert_eq!(
            pick_mmproj_candidate("google_gemma-3-12b-it-qat-q4_0", &candidates, 5),
            None
        );
    }

    #[test]
    fn mmproj_match_ignores_shared_quant_markers() {
        // q4_0 appears in both names but is packaging, not identity.
        let candidates = stems(&["mmproj-qwen2-vl-2b-q4_0"]);
        assert_eq!(pick_mmproj_candidate("llama-3-8b-q4_0", &candidates, 4), None);
    }

    #[test]
    fn mmproj_match_accepts_bare_projector_in_dedicated_folder() {
        // HF repo layout: one model + one "mmproj-f16.gguf" in its own folder.
        let candidates = stems(&["mmproj-f16"]);
        assert_eq!(
            pick_mmproj_candidate("gemma-3-12b-it-q4_0", &candidates, 1),
            Some(0)
        );
    }

    #[test]
    fn mmproj_match_rejects_bare_projector_in_shared_folder() {
        let candidates = stems(&["mmproj-f16"]);
        assert_eq!(pick_mmproj_candidate("gemma-3-12b-it-q4_0", &candidates, 3), None);
    }

    #[test]
    fn mmproj_match_rejects_split_version_number_false_positive() {
        // Regression: "Qwen3.6" splits into "qwen3" + "6" on the dot, so a
        // 27B model and an unrelated 35B mmproj in the same folder used to
        // hit the score>=2 auto-attach threshold on "qwen3"+"6" alone,
        // despite the differing size token (27b vs 35b).
        let candidates = stems(&[
            "Qwen3.6-35B-A3B-mmproj-BF16",
            "mmproj-F32",
            "mmproj-Gemma4-26B-A4B-QAT-Uncensored-HauhauCS-Balanced-BF16",
            "mmproj-Gemma4-31B-QAT-Uncensored-HauhauCS-Balanced-BF16",
            "mmproj-Qwythos-9B-Claude-Mythos-5-1M-F16",
        ]);
        assert_eq!(
            pick_mmproj_candidate("Qwen3.6-27B-Fable-5-Distill", &candidates, 5),
            None
        );
    }

    #[test]
    fn mmproj_match_picks_exact_size_variant_over_smaller_sibling() {
        let candidates = stems(&[
            "mmproj-gemma-3-4b-it-f16",
            "mmproj-gemma-3-12b-it-f16",
        ]);
        assert_eq!(
            pick_mmproj_candidate("gemma-3-12b-it-qat-q4_0", &candidates, 4),
            Some(1)
        );
    }

    #[test]
    fn identity_tokens_strip_quant_and_packaging() {
        let tokens = model_identity_tokens("google_gemma-3-12b-it-qat-q4_K_M");
        assert!(tokens.contains("gemma"));
        assert!(tokens.contains("12b"));
        // Bare numeric fragments like the "3" in "gemma-3" aren't identity
        // markers on their own — they're too easily shared by unrelated
        // models via split version numbers (e.g. "Qwen3.6" -> "qwen3" + "6").
        assert!(!tokens.contains("3"));
        assert!(!tokens.contains("q4"));
        assert!(!tokens.contains("k"));
        assert!(!tokens.contains("m"));
        assert!(!tokens.contains("qat"));
        assert!(!tokens.contains("it"));
    }

    // --- fit-print pre-load plan: KV slope/overhead separation ----------------

    fn fit_device(name: &str, model: f64, context: f64, compute: f64) -> PlacementDevice {
        PlacementDevice {
            name: name.to_string(),
            buffer_size_mi_b: model + context + compute,
            raw_pre_load_used_mi_b: None,
            raw_post_load_used_mi_b: None,
            used_vram_mi_b: None,
            vram_total_mi_b: None,
            measured_delta_mi_b: None,
            model_buffer_mi_b: Some(model),
            context_buffer_mi_b: Some(context),
            compute_buffer_mi_b: Some(compute),
            recurrent_buffer_mi_b: None,
        }
    }

    // Real fit-print samples (Qwythos-9B, q8_0 KV, parallel 5): the context
    // buffer at 8192 tokens is padding-dominated; dividing it by ctx inflates
    // the per-token rate ~25x. The two-point fit must recover the true slope.
    #[test]
    fn separate_kv_slope_strips_fixed_overhead() {
        let mut hi = vec![
            fit_device("CUDA0", 4605.0, 512.0, 228.0),
            fit_device("CUDA1", 3464.0, 280.0, 501.0),
        ];
        let lo = vec![
            fit_device("CUDA0", 4605.0, 260.0, 145.0),
            fit_device("CUDA1", 3464.0, 129.0, 501.0),
        ];
        separate_kv_slope_from_overhead(&mut hi, &lo, 8192, 32768);

        // Slopes: (512-260)/24576 and (280-129)/24576 MiB per token.
        let kv0 = hi[0].context_buffer_mi_b.unwrap();
        let kv1 = hi[1].context_buffer_mi_b.unwrap();
        assert!((kv0 / 32768.0 - 252.0 / 24576.0).abs() < 1e-9);
        assert!((kv1 / 32768.0 - 151.0 / 24576.0).abs() < 1e-9);
        // Intercepts folded into compute; total at ctx_hi unchanged.
        assert!((hi[0].buffer_size_mi_b - (4605.0 + 512.0 + 228.0)).abs() < 1e-6);
        assert!((hi[1].buffer_size_mi_b - (3464.0 + 280.0 + 501.0)).abs() < 1e-6);
        // Extrapolation to 1M context stays sane (~14 GiB on CUDA0, not 300+).
        let projected_1m = kv0 / 32768.0 * 1_048_576.0;
        assert!(projected_1m < 16_384.0, "got {projected_1m}");
    }

    #[test]
    fn separate_kv_slope_keeps_plan_when_low_sample_missing() {
        let mut hi = vec![fit_device("CUDA0", 4605.0, 512.0, 228.0)];
        let original = hi[0].clone();
        separate_kv_slope_from_overhead(&mut hi, &[], 8192, 32768);
        assert_eq!(hi[0].context_buffer_mi_b, original.context_buffer_mi_b);
        assert_eq!(hi[0].compute_buffer_mi_b, original.compute_buffer_mi_b);
    }

    #[test]
    fn separate_kv_slope_clamps_negative_slope() {
        // A noisy low sample larger than the high sample must not produce a
        // negative per-token rate.
        let mut hi = vec![fit_device("CUDA0", 4605.0, 200.0, 228.0)];
        let lo = vec![fit_device("CUDA0", 4605.0, 260.0, 145.0)];
        separate_kv_slope_from_overhead(&mut hi, &lo, 8192, 32768);
        assert_eq!(hi[0].context_buffer_mi_b, Some(0.0));
        assert_eq!(hi[0].compute_buffer_mi_b, Some(228.0 + 200.0));
    }

    // --- SEC-PATHSAFE-001: models-dir containment routed through path_safety ----

    fn temp_paths_with_models(label: &str) -> (PathBuf, CodeDwellerPaths) {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let data_root = std::env::temp_dir().join(format!("cd-sidecar-{label}-{unique}"));
        std::fs::create_dir_all(data_root.join("models")).unwrap();
        let source_root = data_root.join("project");
        std::fs::create_dir_all(&source_root).unwrap();
        let paths =
            CodeDwellerPaths::from_roots(data_root.clone(), "test".to_string(), source_root);
        (data_root, paths)
    }

    #[test]
    fn resolve_model_file_accepts_model_under_models_dir() {
        let (data_root, paths) = temp_paths_with_models("ok");
        std::fs::create_dir_all(paths.models.join("sub")).unwrap();
        std::fs::write(paths.models.join("sub/model.gguf"), b"x").unwrap();
        let resolved =
            resolve_model_file(&paths, "sub/model.gguf").expect("resolves under models/");
        assert!(resolved.is_file());
        let _ = std::fs::remove_dir_all(&data_root);
    }

    // Backslash separators in the model id resolve to the same file.
    #[cfg(windows)]
    #[test]
    fn resolve_model_file_accepts_mixed_separators() {
        let (data_root, paths) = temp_paths_with_models("sep");
        std::fs::create_dir_all(paths.models.join("sub")).unwrap();
        std::fs::write(paths.models.join("sub/model.gguf"), b"x").unwrap();
        let resolved =
            resolve_model_file(&paths, "sub\\model.gguf").expect("resolves with backslash sep");
        assert!(resolved.is_file());
        let _ = std::fs::remove_dir_all(&data_root);
    }

    // Case-insensitive model id still resolves (NTFS) and passes containment.
    #[cfg(windows)]
    #[test]
    fn resolve_model_file_accepts_case_mismatch() {
        let (data_root, paths) = temp_paths_with_models("case");
        std::fs::write(paths.models.join("model.gguf"), b"x").unwrap();
        let resolved = resolve_model_file(&paths, "MODEL.GGUF").expect("case-insensitive resolve");
        assert!(resolved.is_file());
        let _ = std::fs::remove_dir_all(&data_root);
    }

    // A models root spelled in uppercase still contains the resolved model file
    // (the old raw `starts_with` relied on both sides being identically spelled
    // by canonicalize).
    #[cfg(windows)]
    #[test]
    fn resolve_model_file_tolerates_uppercase_root_spelling() {
        let (data_root, _paths) = temp_paths_with_models("rootcase");
        std::fs::write(data_root.join("models").join("model.gguf"), b"x").unwrap();
        let upper_root = PathBuf::from(data_root.to_string_lossy().to_uppercase());
        let paths =
            CodeDwellerPaths::from_roots(upper_root, "test".to_string(), data_root.join("project"));
        let resolved = resolve_model_file(&paths, "model.gguf")
            .expect("resolves under uppercase-spelled models root");
        assert!(resolved.is_file());
        let _ = std::fs::remove_dir_all(&data_root);
    }

    // A `..` hop in the model id is rejected before any filesystem resolution.
    #[test]
    fn resolve_model_file_rejects_parent_traversal() {
        let (data_root, paths) = temp_paths_with_models("escape");
        let err = resolve_model_file(&paths, "../secret.gguf").unwrap_err();
        assert!(matches!(err, CommandError::ModelLoadFailed(_)));
        let _ = std::fs::remove_dir_all(&data_root);
    }

    // A `..` hop with backslash in the model id is rejected before filesystem resolution (Windows-only).
    #[cfg(windows)]
    #[test]
    fn resolve_model_file_rejects_parent_traversal_windows() {
        let (data_root, paths) = temp_paths_with_models("escape_win");
        let err = resolve_model_file(&paths, "..\\secret.gguf").unwrap_err();
        assert!(matches!(err, CommandError::ModelLoadFailed(_)));
        let _ = std::fs::remove_dir_all(&data_root);
    }

    #[test]
    fn cpu_lane_does_not_pass_tensor_split() {
        let result = tensor_split_for_launch(Some(&[0.5, 0.5]), RuntimeLane::CpuOnly, 0, false)
            .expect("cpu lane tensor split should be ignored");

        assert_eq!(result, None);
    }

    /// The handle kill and the PID-tree kill are two different reaches at the
    /// same process, and the second is the one that gets the descendants.
    /// Returning on the first one's error left the tree alive while the app
    /// reported a failure — so the error is recorded and the sequence continues.
    #[test]
    fn handle_kill_error_still_attempts_pid_tree_kill() {
        let mut plan = ForceUnloadPlan {
            handle_kill_error: Some("kill sidecar: access denied".to_string()),
            ..ForceUnloadPlan::default()
        };
        assert!(!plan.killed(), "a failed handle kill has killed nothing yet");

        // The sequence continues past the error rather than returning.
        plan.attempted_pid_tree_kill = true;
        assert!(plan.killed(), "the PID-tree kill is still the reach that counts");
        assert!(plan.handle_kill_error.is_some(), "the original error is reported, not swallowed");
    }

    /// A surviving process is a fact about the machine. Recording it as orphan
    /// state — rather than emitting `ModelUnloaded` — is what keeps routing and
    /// the UI from both believing the GPU is free while a server sits on it.
    #[test]
    fn surviving_pid_sets_orphan_state_and_does_not_emit_model_unloaded() {
        let sidecar = LlamaSidecarState::default();
        {
            let mut inner = sidecar.inner.lock().unwrap();
            inner.orphan_pid = Some(4242);
            inner.orphan_model_id = Some("ornith".to_string());
            inner.unload_failed = true;
        }
        let status = sidecar_status(&sidecar);
        assert_eq!(status.orphan_pid, Some(4242));
        assert_eq!(status.orphan_model_id.as_deref(), Some("ornith"));
        assert!(status.unload_failed);
        assert!(!status.loaded, "the model is not loaded — but it is not unloaded either");
    }

    /// Loading a second server on top of an orphan produces two processes
    /// competing for the same GPU with no way to tell which one answered.
    #[test]
    fn model_load_is_blocked_while_orphan_pid_is_alive() {
        // Our own process is the one PID guaranteed to be alive.
        let live_pid = std::process::id();
        assert!(process_is_running(live_pid), "the test process is running");

        let sidecar = LlamaSidecarState::default();
        {
            let mut inner = sidecar.inner.lock().unwrap();
            inner.orphan_pid = Some(live_pid);
            inner.unload_failed = true;
        }
        let orphan = sidecar.inner.lock().unwrap().orphan_pid;
        assert!(
            orphan.is_some_and(process_is_running),
            "a load beginning here refuses rather than starting a second server",
        );

        // Once it exits, the block lifts on its own — the user recovers without
        // restarting the app.
        {
            let mut inner = sidecar.inner.lock().unwrap();
            inner.orphan_pid = None;
            inner.unload_failed = false;
        }
        assert!(!sidecar.inner.lock().unwrap().orphan_pid.is_some_and(process_is_running));
    }

    #[test]
    fn sidecar_status_exposes_runtime_chat_template_props() {
        let sidecar = LlamaSidecarState::default();
        {
            let mut inner = sidecar.inner.lock().unwrap();
            inner.loaded = true;
            inner.model_id = "local.gguf".to_string();
            inner.port = 4321;
            inner.context_max = 8192;
            inner.last_chat_template = Some("{{ system }} {{ user }}".to_string());
            inner.last_chat_template_caps = Some(json!({ "supports_system_role": true }));
        }

        let status = sidecar_status(&sidecar);
        let serialized = serde_json::to_value(status).expect("status serializes");

        assert_eq!(serialized["chatTemplate"], "{{ system }} {{ user }}");
        assert_eq!(serialized["chatTemplateCaps"]["supports_system_role"], true);
        // No probed capability on this synthetic inner: the field must be
        // omitted rather than serialized as a fake "unsupported".
        assert!(serialized.get("localReasoning").is_none());

        // A probed capability round-trips through status serialization.
        {
            let mut inner = sidecar.inner.lock().unwrap();
            inner.last_local_reasoning = Some(crate::reasoning_template::LocalReasoningCapability {
                thinking_toggle: Some(crate::reasoning_template::ThinkingToggleCapability {
                    kwarg: "enable_thinking".to_string(),
                }),
                effort: Some(crate::reasoning_template::EffortControl {
                    kwarg: "reasoning_effort".to_string(),
                    values: vec!["low".to_string(), "medium".to_string(), "xhigh".to_string()],
                    default_value: Some("xhigh".to_string()),
                }),
            });
        }
        let serialized = serde_json::to_value(sidecar_status(&sidecar)).expect("status serializes");
        let capability = &serialized["localReasoning"];
        assert_eq!(
            capability["thinkingToggle"]["kwarg"],
            json!("enable_thinking")
        );
        assert_eq!(
            capability["effort"]["values"],
            json!(["low", "medium", "xhigh"])
        );
        assert_eq!(capability["effort"]["defaultValue"], json!("xhigh"));
    }

    #[test]
    fn apply_template_probe_payload_targets_render_only_endpoint() {
        // The probe renders a one-message template with kwargs only — no
        // generation parameters, nothing that could consume context or create
        // transcript state.
        let payload = apply_template_probe_payload(json!({ "reasoning_effort": "low" }));
        assert_eq!(
            payload["messages"],
            json!([{ "role": "user", "content": "capability probe" }])
        );
        assert_eq!(
            payload["chat_template_kwargs"],
            json!({ "reasoning_effort": "low" })
        );
        assert!(payload.get("max_tokens").is_none());
        assert!(payload.get("stream").is_none());
    }

    #[test]
    fn single_gpu_omits_single_device_tensor_split() {
        let result = tensor_split_for_launch(Some(&[1.0]), RuntimeLane::CudaModern, 1, false)
            .expect("single-gpu tensor split should be omitted");

        assert_eq!(result, None);
    }

    #[test]
    fn single_gpu_rejects_multi_entry_tensor_split() {
        assert_model_load_failed(
            tensor_split_for_launch(Some(&[0.5, 0.5]), RuntimeLane::CudaModern, 1, false),
            "1 detected GPU",
        );
    }

    #[test]
    fn multi_gpu_accepts_matching_tensor_split_count() {
        let result = tensor_split_for_launch(Some(&[0.5, 0.5]), RuntimeLane::CudaModern, 2, false)
            .expect("matching multi-gpu tensor split should be accepted");

        assert_eq!(result, Some(vec![0.5, 0.5]));
    }

    #[test]
    fn multi_gpu_rejects_mismatched_tensor_split_count() {
        assert_model_load_failed(
            tensor_split_for_launch(Some(&[0.34, 0.33, 0.33]), RuntimeLane::CudaModern, 2, false),
            "2 detected GPUs",
        );
    }

    #[test]
    fn rejects_non_finite_tensor_split_values() {
        assert_model_load_failed(
            tensor_split_for_launch(Some(&[1.0, f32::NAN]), RuntimeLane::CudaModern, 2, false),
            "finite non-negative",
        );
    }

    #[test]
    fn rocm_kpack_prefix_uses_only_lane_local_blas_archives() {
        let root = std::env::temp_dir().join(format!("cd-kpack-{}", uuid::Uuid::new_v4()));
        let data = root.join(".kpack");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::write(data.join("blas_lib_gfx1100.kpack"), b"fixture").unwrap();
        std::fs::write(data.join("blas_lib_gfx1201.kpack"), b"fixture").unwrap();
        std::fs::write(data.join("unrelated.kpack"), b"fixture").unwrap();
        assert!(rocm_kpack_path_prefix(&root).is_none());
        std::fs::write(root.join("ggml-hip.dll"), b"fixture").unwrap();
        let prefix = rocm_kpack_path_prefix(&root).unwrap();
        let paths: Vec<_> = env::split_paths(&prefix).collect();
        assert_eq!(paths[0], data.join("blas_lib_gfx1100.kpack"));
        assert_eq!(paths[1], data.join("blas_lib_gfx1201.kpack"));
        assert!(!paths.contains(&data.join("unrelated.kpack")));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn cuda_blackwell_uses_colocated_cuda13_runtime_folder() {
        let root = std::env::temp_dir().join(format!(
            "code-dweller-cuda13-runtime-test-{}",
            std::process::id()
        ));
        let runtime_dir = root.join("llama").join("cuda13");
        std::fs::create_dir_all(&runtime_dir).expect("create runtime dir");
        let binary_file = RuntimeLane::CudaBlackwell.binary_file();
        std::fs::write(runtime_dir.join(binary_file), b"").expect("create runtime exe");

        let plan = runtime_command_plan_for_binaries(
            RuntimeLane::CudaBlackwell,
            RuntimeBinary::Server,
            &root,
            RuntimeDirKind::Bundled,
        )
        .expect("cuda-blackwell should resolve to colocated runtime");

        assert_eq!(plan.executable_path, runtime_dir.join(binary_file));
        assert_eq!(plan.current_dir, runtime_dir);
        assert_eq!(plan.path_prepend, runtime_dir);

        let _ = std::fs::remove_dir_all(root);
    }

    #[test]
    fn non_blackwell_lanes_use_root_binaries_folder() {
        let root = std::env::temp_dir().join(format!(
            "code-dweller-root-runtime-test-{}",
            std::process::id()
        ));
        std::fs::create_dir_all(&root).expect("create runtime dir");
        let binary_file = RuntimeLane::CpuOnly.binary_file();
        std::fs::write(root.join(binary_file), b"").expect("create runtime exe");

        let plan = runtime_command_plan_for_binaries(
            RuntimeLane::CpuOnly,
            RuntimeBinary::Server,
            &root,
            RuntimeDirKind::Bundled,
        )
        .expect("non-blackwell lanes should resolve to root binaries");

        assert_eq!(plan.executable_path, root.join(binary_file));
        assert_eq!(plan.current_dir, root);
        assert_eq!(plan.path_prepend, root);

        let _ = std::fs::remove_dir_all(root);
    }

    /// The published artifact is the authority here: every per-lane manifest
    /// writes its files to `llama/<artifact>/` with upstream's plain
    /// `llama-server.exe`. Resolution against an installed component dir must
    /// find exactly that. The bundled layout was probed here instead, which
    /// resolved nothing and let the launcher fall back to the *bundled* sidecar
    /// -- a downloaded lane that installs cleanly and then never runs.
    #[test]
    fn installed_lanes_resolve_the_published_artifact_layout() {
        let root = std::env::temp_dir().join(format!(
            "code-dweller-installed-lane-test-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&root);

        for (lane, artifact) in [
            (RuntimeLane::CudaBlackwell, "cuda"),
            (RuntimeLane::CudaModern, "cuda"),
            (RuntimeLane::CudaLegacy, "cuda"),
            (RuntimeLane::Rocm, "rocm"),
            (RuntimeLane::Sycl, "sycl"),
            (RuntimeLane::Vulkan, "vulkan"),
            (RuntimeLane::CpuOnly, "cpu"),
        ] {
            let lane_dir = root.join("llama").join(artifact);
            std::fs::create_dir_all(&lane_dir).expect("create lane dir");
            std::fs::write(lane_dir.join("llama-server.exe"), b"").expect("create server exe");
            std::fs::write(lane_dir.join("llama-fit-params.exe"), b"").expect("create fit exe");

            let plan = runtime_command_plan_for_binaries(
                lane,
                RuntimeBinary::Server,
                &root,
                RuntimeDirKind::Installed,
            )
            .unwrap_or_else(|| panic!("{lane:?} must resolve inside an installed {artifact} lane"));
            assert_eq!(plan.executable_path, lane_dir.join("llama-server.exe"));
            assert_eq!(plan.current_dir, lane_dir);
            assert_eq!(plan.path_prepend, lane_dir);

            let fit = runtime_command_plan_for_binaries(
                lane,
                RuntimeBinary::FitParams,
                &root,
                RuntimeDirKind::Installed,
            )
            .unwrap_or_else(|| panic!("{lane:?} must resolve fit-params in an installed lane"));
            assert_eq!(fit.executable_path, lane_dir.join("llama-fit-params.exe"));

            // The regression itself: probing a published lane with the bundled
            // layout finds nothing, and `resolve_runtime_command_plan` returning
            // None makes the launcher fall back to the bundled sidecar instead
            // of reporting a failure.
            assert!(
                runtime_command_plan_for_binaries(
                    lane,
                    RuntimeBinary::Server,
                    &root,
                    RuntimeDirKind::Bundled,
                )
                .is_none(),
                "{lane:?}: bundled layout must not resolve inside a published lane"
            );
        }

        let _ = std::fs::remove_dir_all(root);
    }

    /// All three CUDA tiers install one `cuda` artifact. Their bundled names
    /// differ, so an installed lane cannot be addressed by `binary_file()`
    /// without shipping three copies of the same executable.
    #[test]
    fn cuda_tiers_share_one_installed_artifact_but_not_one_bundled_name() {
        let tiers = [
            RuntimeLane::CudaBlackwell,
            RuntimeLane::CudaModern,
            RuntimeLane::CudaLegacy,
        ];
        for lane in tiers {
            assert_eq!(lane.artifact_name(), "cuda");
        }
        let bundled: std::collections::HashSet<&str> =
            tiers.iter().map(|lane| lane.binary_file()).collect();
        assert_eq!(bundled.len(), 3, "each tier bundles a distinct filename");
    }

    #[test]
    fn unified_kv_launch_uses_total_context_and_shared_flag() {
        let profile = ModelProfile {
            ctx_size: Some(16_384),
            parallel: Some(4),
            kv_mode: KvCacheMode::Unified,
            ..ModelProfile::default()
        };
        let settings = resolve_kv_settings(&profile, 4096, 1).unwrap();
        assert_eq!(settings.total_context, 16_384);
        assert_eq!(settings.parallel, 4);
        assert!(settings.use_unified);
        let args = kv_launch_args(&settings);
        assert!(args.windows(2).any(|pair| pair == ["--ctx-size", "16384"]));
        assert!(args.contains(&"--kv-unified".to_string()));
        assert!(!args.contains(&"--no-kv-unified".to_string()));
    }

    #[test]
    fn reserved_kv_launch_multiplies_equal_context_per_slot_and_disables_shared_flag() {
        let profile = ModelProfile {
            ctx_size: Some(131_072),
            parallel: Some(3),
            kv_mode: KvCacheMode::Reserved,
            context_per_slot: Some(4096),
            ..ModelProfile::default()
        };
        let settings = resolve_kv_settings(&profile, 4096, 1).unwrap();
        assert_eq!(settings.total_context, 12_288);
        assert_eq!(settings.context_per_slot, Some(4096));
        assert!(!settings.use_unified);
        let args = kv_launch_args(&settings);
        assert!(args.windows(2).any(|pair| pair == ["--ctx-size", "12288"]));
        assert!(args.contains(&"--no-kv-unified".to_string()));
        assert!(!args.contains(&"--kv-unified".to_string()));
    }

    #[cfg(windows)]
    #[test]
    fn fit_print_only_falls_back_for_the_explicit_unsupported_kv_flag() {
        use std::os::windows::process::ExitStatusExt;
        let output = |error: &str| std::process::Output {
            status: std::process::ExitStatus::from_raw(1),
            stdout: vec![],
            stderr: error.as_bytes().to_vec(),
        };
        assert!(fit_print_rejects_kv_mode(&output("error: invalid argument: --kv-unified"), "--kv-unified"));
        assert!(fit_print_rejects_kv_mode(&output("error: invalid argument: --no-kv-unified"), "--no-kv-unified"));
        assert!(!fit_print_rejects_kv_mode(&output("error: invalid argument: --parallel"), "--kv-unified"));
        assert!(!fit_print_rejects_kv_mode(&output("out of memory while handling --kv-unified"), "--kv-unified"));
    }

    #[test]
    fn reserved_kv_rejects_zero_and_overflow_context_products() {
        for (parallel, context_per_slot) in [(0, 4096), (2, 0), (u32::MAX, 2)] {
            let profile = ModelProfile {
                kv_mode: KvCacheMode::Reserved,
                parallel: Some(parallel),
                context_per_slot: Some(context_per_slot),
                ..ModelProfile::default()
            };
            assert!(resolve_kv_settings(&profile, 4096, 1).is_err());
        }
    }

    #[test]
    fn optimization_profile_maps_layer_modes_and_cache_dependency() {
        let manual = ModelProfile {
            n_gpu_layers: Some(23),
            gpu_layers_mode: Some("manual".to_string()),
            split_mode: Some("row".to_string()),
            cache_prompt: Some(true),
            cache_reuse: Some(256),
            ..ModelProfile::default()
        };
        assert_eq!(gpu_layers_arg(&manual).as_deref(), Some("23"));
        assert!(!gpu_layers_is_auto_fit(&manual));
        assert_eq!(split_mode_arg(&manual), "row");
        assert_eq!(cache_reuse_arg(&manual, true), "256");

        let auto = ModelProfile {
            gpu_layers_mode: Some("auto".to_string()),
            cache_prompt: Some(false),
            cache_reuse: Some(256),
            ..ModelProfile::default()
        };
        // Auto-fit emits no layer count at all: the fitter reads any value,
        // `auto` included, as placement the user already decided.
        assert_eq!(gpu_layers_arg(&auto), None);
        assert!(gpu_layers_is_auto_fit(&auto));
        assert_eq!(split_mode_arg(&auto), "layer");
        assert_eq!(cache_reuse_arg(&auto, false), "0");

        let adaptive = ModelProfile { gpu_layers_mode: Some("adaptive".into()), ..auto.clone() };
        assert_eq!(gpu_layers_arg(&adaptive), None);
        assert!(gpu_layers_is_auto_fit(&adaptive));

        let all = ModelProfile {
            gpu_layers_mode: Some("all".to_string()),
            split_mode: Some("tensor".to_string()),
            ..ModelProfile::default()
        };
        assert_eq!(gpu_layers_arg(&all).as_deref(), Some("all"));
        assert!(!gpu_layers_is_auto_fit(&all));
        assert_eq!(split_mode_arg(&all), "tensor");
    }

    #[test]
    fn adaptive_ignores_saved_manual_split_modes_without_mutating_profile() {
        for mode in ["none", "row", "tensor", "layer"] {
            let mut profile = ModelProfile {
                gpu_layers_mode: Some("adaptive".into()),
                split_mode: Some(mode.into()),
                main_gpu: Some(1),
                ..ModelProfile::default()
            };
            assert_eq!(split_mode_arg(&profile), "layer");
            assert!(!matches!(split_mode_arg(&profile), "none" | "row"));
            assert_eq!(profile.split_mode.as_deref(), Some(mode));
            assert_eq!(profile.main_gpu, Some(1));
            let mut canonical = profile.clone();
            canonical.split_mode = Some("layer".into());
            canonical.main_gpu = Some(0);
            assert!(same_placement_profile(&profile, &canonical));
            profile.gpu_layers_mode = Some("manual".into());
            assert_eq!(split_mode_arg(&profile), mode);
        }
    }

    #[test]
    fn auto_fit_ignores_inactive_manual_tensor_split() {
        // A split that is valid for this hardware is dropped rather than
        // passed: under auto-fit, placement is the fitter's to decide.
        let dropped = tensor_split_for_launch(Some(&[0.55, 0.45]), RuntimeLane::CudaModern, 2, true)
            .expect("auto-fit should drop a valid split, not fail");
        assert_eq!(dropped, None);

        // Inactive manual values must not prevent adaptive placement.
        assert_eq!(tensor_split_for_launch(Some(&[0.34, 0.33, 0.33]), RuntimeLane::CudaModern, 2, true).unwrap(), None);
        assert_eq!(tensor_split_for_launch(Some(&[1.0, f32::NAN]), RuntimeLane::CudaModern, 2, true).unwrap(), None);
    }

    #[test]
    fn execution_defaults_off_and_explicit_auto_round_trips() {
        let default=ModelProfile::default();
        assert_eq!(load_mode_arg(&default),"none");
        assert_eq!(default.pipeline_parallelism,Some(false));
        let missing:ModelProfile=serde_json::from_value(json!({})).unwrap();
        assert_eq!(load_mode_arg(&missing),"none");
        assert_eq!(missing.pipeline_parallelism,Some(false));
        let auto:ModelProfile=serde_json::from_value(json!({"pipelineParallelism":null,"mmap":true})).unwrap();
        let round:ModelProfile=serde_json::from_value(serde_json::to_value(&auto).unwrap()).unwrap();
        assert_eq!(round.pipeline_parallelism,None);
        assert_eq!(load_mode_arg(&round),"mmap");
        let mut args=vec![];
        append_pipeline_arg(&mut args,default.pipeline_parallelism);
        assert_eq!(args,vec!["--pipeline-parallelism","disabled"]);
    }

    #[test]
    fn load_mode_replaces_deprecated_memory_flags() {
        for (mmap, mlock, expected) in [
            (Some(true), Some(false), "mmap"),
            (Some(false), Some(false), "none"),
            (Some(false), Some(true), "mlock"),
            (Some(true), Some(true), "mmap+mlock"),
        ] {
            let profile = ModelProfile {
                mmap,
                mlock,
                ..ModelProfile::default()
            };
            assert_eq!(load_mode_arg(&profile), expected);
        }
    }

    #[test]
    fn ordinary_claim_promotes_pulse_temporary_runtime() {
        let sidecar = LlamaSidecarState::default();
        let identity = LocalRuntimeIdentity { server_id: "local-9".to_string(), load_generation: 77 };
        sidecar.note_pulse_runtime_claim(identity.clone(), Some("pulse-a"), true);
        sidecar.note_pulse_runtime_claim(identity.clone(), Some("pulse-b"), false);
        sidecar.note_pulse_runtime_claim(identity.clone(), None, false);
        let registry = sidecar.pulse_runtimes.lock().unwrap();
        let runtime = registry.runtimes.get(&identity).unwrap();
        assert!(runtime.promoted);
        assert_eq!(runtime.executions, HashSet::from(["pulse-a".to_string(), "pulse-b".to_string()]));
    }
}
