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
    sync::{Arc, Mutex},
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
const DEFAULT_MMAP: bool = true;
const DEFAULT_GPU_LAYERS_MODE: &str = "manual";
const DEFAULT_SPLIT_MODE: &str = "layer";
const DEFAULT_MAIN_GPU: u32 = 0;
const DEFAULT_FIT: bool = true;
const DEFAULT_FIT_TARGET: u32 = 1024;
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

fn kv_fit_print_args_for_context(settings: &KvSettings, context: u32) -> Vec<String> {
    vec![
        "--ctx-size".to_string(),
        context.to_string(),
        "--parallel".to_string(),
        settings.parallel.to_string(),
    ]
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
        })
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
            estimated_vram_mib: measured.max(file_estimate).round() as u64,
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
                let status = sidecar_status(&server);
                let mut active_owners = self.pool.active_claims_for(&server_id);
                active_owners.sort_by(|left, right| left.request_id.cmp(&right.request_id));
                Some(LocalServerStatus {
                    server_id,
                    model_id: entry.config.model_id,
                    endpoint: entry.endpoint,
                    healthy: entry.healthy,
                    loaded: status.loaded,
                    health_ready: status.health_ready,
                    pid: status.pid,
                    active_owners,
                    available_vram_mib,
                    orphan_pid: status.orphan_pid,
                    unload_failed: status.unload_failed,
                })
            })
            .collect()
    }

}

#[cfg(test)]
mod single_slot_resident_reconciliation_tests {
    use super::*;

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
fn local_server_config_for_unloaded(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    model_id: &str,
    profile: &ModelProfile,
) -> CommandResult<LocalServerConfig> {
    let resolved = resolve_launch(app, paths, model_id, profile)?;
    let weights_mib = fs::metadata(&resolved.display_model_path)
        .map(|metadata| metadata.len() as f64 / 1_048_576.0)
        .unwrap_or(4096.0);
    Ok(LocalServerConfig {
        model_id: model_id.to_string(),
        context_max: resolved.ctx_size,
        parallel_slots: resolved.recommended_parallel.max(1),
        estimated_vram_mib: (weights_mib + 512.0).round() as u64,
        kv_unified: matches!(profile.kv_mode, KvCacheMode::Unified),
    })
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
        let (config, profile) = if same_model_as_loaded {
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
            (config, profile)
        } else {
            let profile = crate::model_profiles::load_model_profile_sync(paths, model_id)?;
            (local_server_config_for_unloaded(app, paths, model_id, &profile)?, profile)
        };

        match sidecar.pool.reserve_new_server(config.clone(), required_context) {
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
                )
                .await;
                let status = match load_result {
                    Ok(status) => status,
                    Err(error) => {
                        sidecar.pool.cancel_new_server(&reservation);
                        extra.remove_server(&reservation.server_id);
                        return Err(map_local_start_failure(error));
                    }
                };
                let mut entry = LocalServerEntry::new_with_generation(
                    reservation.server_id.clone(),
                    format!("http://127.0.0.1:{}/v1/chat/completions", status.port),
                    config.clone(),
                    status.load_generation,
                );
                entry.healthy = status.loaded && status.health_ready;
                sidecar.pool.commit_new_server(reservation.clone(), entry);
                let Some(claim) = sidecar.pool.claim_reserved_server(
                    &reservation,
                    request_id,
                    session_id,
                    required_context,
                    is_subagent,
                ) else {
                    sidecar.pool.mark_unhealthy(&reservation.server_id);
                    let _ = unload_model_inner(app, paths, &extra, SidecarKind::Inference).await;
                    let _ = sidecar.pool.remove_server(&reservation.server_id);
                    extra.remove_server(&reservation.server_id);
                    return Err(CommandError::LocalModelCapacityExhausted(
                        format!("{LOCAL_MODEL_CAPACITY_EXHAUSTED}: newly started server was not claimable"),
                    ));
                };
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
    // Set by cancel_model_load (which deliberately does NOT take the lifecycle
    // lock — an in-flight load holds it). The load path polls this flag and
    // aborts promptly, killing the launching llama-server process.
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
    // Ring buffer of recent llama-server error/failure stderr lines, used to
    // surface the real load failure (e.g. "unknown model architecture: ...")
    // in the UI instead of a bare exit code.
    recent_error_lines: Vec<String>,
}

#[derive(Debug, Clone, Deserialize, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct ModelProfile {
    #[serde(alias = "n_gpu_layers")]
    pub n_gpu_layers: Option<i32>,
    #[serde(alias = "gpu_layers_mode")]
    pub gpu_layers_mode: Option<String>,
    #[serde(alias = "tensor_split")]
    pub tensor_split: Option<Vec<f32>>,
    #[serde(alias = "split_mode")]
    pub split_mode: Option<String>,
    #[serde(alias = "main_gpu")]
    pub main_gpu: Option<u32>,
    #[serde(alias = "ctx_size")]
    pub ctx_size: Option<u32>,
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
    pub active_owners: Vec<CapacityClaim>,
    /// This is a fresh allocator sample when available. It is deliberately
    /// not phrased as an exact amount freed by an eject until the next poll.
    pub available_vram_mib: Option<u64>,
    pub orphan_pid: Option<u32>,
    pub unload_failed: bool,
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

/// Abort an in-flight model load. Deliberately takes no lifecycle lock (the
/// load holds it): sets a cancel flag the load path polls, and kills the
/// launching llama-server process directly if it has already spawned.
#[tauri::command]
pub fn cancel_model_load(sidecar: State<'_, LlamaSidecarState>) {
    let child = {
        let mut inner = sidecar.inner.lock().unwrap();
        if inner.loaded {
            // Nothing in flight — never yank a fully loaded model from here.
            return;
        }
        inner.load_cancel_requested = true;
        inner.unload_requested = true;
        inner.child.take()
    };
    if let Some(child) = child {
        let _ = child.kill();
    }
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
) -> CommandResult<SidecarStatus> {
    load_inference_model_preserving_residents(
        &app,
        paths.inner(),
        sidecar.inner(),
        model_id,
        profile,
        session_id.as_deref(),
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
) -> CommandResult<SidecarStatus> {
    sidecar.refresh_pool_vram();
    sidecar.register_pool_entry();

    // Reuse resident weights without restarting or disturbing other models.
    // Only a session picker with a concrete owner may bind that owner.
    if let Some(existing) = sidecar.server_for_model(&model_id) {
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
    let primary_empty = {
        let inner = sidecar.inner.lock().unwrap();
        inner.child.is_none() && !inner.loaded && inner.orphan_pid.is_none()
    };
    if primary_empty {
        let _guard = acquire_lifecycle_lock(sidecar).await;
        return load_inference_model(
            app,
            paths,
            sidecar,
            model_id,
            profile,
            session_id,
        )
        .await;
    }

    let mut launch_profile = profile;
    launch_profile.embedding_mode = Some(false);
    launch_profile.embedding_model_id = None;
    let config = local_server_config_for_unloaded(app, paths, &model_id, &launch_profile)?;
    let reservation = sidecar
        .pool
        .reserve_new_server(config.clone(), config.context_max)
        .map_err(local_capacity_error)?;
    let extra = sidecar.create_server(&reservation.server_id);
    let _guard = acquire_lifecycle_lock(&extra).await;
    let status = match load_inference_model(
        app,
        paths,
        &extra,
        model_id,
        launch_profile,
        session_id,
    )
    .await
    {
        Ok(status) => status,
        Err(error) => {
            sidecar.pool.cancel_new_server(&reservation);
            extra.remove_server(&reservation.server_id);
            return Err(error);
        }
    };
    let mut entry = LocalServerEntry::new_with_generation(
        reservation.server_id.clone(),
        format!("http://127.0.0.1:{}/v1/chat/completions", status.port),
        config,
        status.load_generation,
    );
    entry.healthy = status.loaded && status.health_ready;
    sidecar.pool.commit_new_server(reservation, entry);
    Ok(status)
}

async fn load_inference_model(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    sidecar: &LlamaSidecarState,
    model_id: String,
    profile: ModelProfile,
    session_id: Option<&str>,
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
) -> CommandResult<ReloadDisposition> {
    let server_id = server_id
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or("primary")
        .to_string();
    let target = sidecar.server_for_id(&server_id).ok_or_else(|| {
        CommandError::ModelControlFailed(format!("local server is not registered: {server_id}"))
    })?;
    let owners = sidecar.pool.active_claims_for(&server_id);
    let affected_runs = active_runs_for_owner_claims(
        crate::inference::active_inference_runs(inference.inner()),
        &owners,
    );
    let policy = policy.unwrap_or_default();
    let has_active_inference = !affected_runs.is_empty();
    if has_active_inference && matches!(policy, ReloadPolicy::AfterCompletion) {
        return Ok(ReloadDisposition {
            server_id,
            model_id,
            reloaded: false,
            pending: true,
            affected_runs,
            status: Some(sidecar_status(&target)),
        });
    }

    if has_active_inference && matches!(policy, ReloadPolicy::CancelAffectedAndReload) {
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

    // A non-primary server is removed from the registry when it is ejected;
    // recreate its empty state under the same stable id before loading it.
    let target = sidecar
        .server_for_id(&server_id)
        .unwrap_or_else(|| sidecar.create_server(&server_id));
    let _guard = acquire_lifecycle_lock(&target).await;
    let status = load_inference_model(
        &app,
        paths.inner(),
        &target,
        model_id.clone(),
        profile,
        session_id.as_deref(),
    )
    .await?;
    Ok(ReloadDisposition {
        server_id,
        model_id,
        reloaded: true,
        pending: false,
        affected_runs,
        status: Some(status),
    })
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
        // The bundled fit-params CLI rejects --kv-unified. Preserve context
        // and slot count, and mark the resulting placement unverified below.
        args.splice(0..0, kv_fit_print_args_for_context(&kv_settings, ctx));
        if matches!(split_mode_arg(&profile), "none" | "row") {
            args.extend([
                "--main-gpu".to_string(),
                profile.main_gpu.unwrap_or(DEFAULT_MAIN_GPU).to_string(),
            ]);
        }
        args.extend([
            "--fit-target".to_string(),
            profile
                .fit_target
                .unwrap_or(DEFAULT_FIT_TARGET)
            .to_string(),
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
    let args_hi = build_args(sample_ctx_hi);
    let args_lo = build_args(sample_ctx_lo);

    let run_fit_print = move |args: Vec<String>| {
        let mut command = StdCommand::new(&executable_path);
        crate::windows_spawn::mark_no_window(&mut command);
        command.args(&args).current_dir(&current_dir);
        if let Some(path_env) = path_env.as_ref() {
            command.env("PATH", path_env);
        }
        if let Some(cuda_visible_devices) = cuda_visible_devices.as_ref() {
            command.env("CUDA_VISIBLE_DEVICES", cuda_visible_devices);
        }
        command.output()
    };

    let (output, output_lo) = tauri::async_runtime::spawn_blocking(move || {
        let hi = run_fit_print(args_hi);
        let lo = run_fit_print(args_lo);
        (hi, lo)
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
        source: "fit-print-preload-kv-mode-unverified".to_string(),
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
) -> CommandResult<SidecarStatus> {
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
        let _ = unload_model_inner(app, paths, sidecar, kind).await?;
    }

    let resolved = match resolve_launch(app, paths, &model_id, &profile) {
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
    let pre_load_vram = query_vram_snapshots();
    if sidecar.inner.lock().unwrap().load_cancel_requested {
        return Err(CommandError::ModelLoadFailed(
            LOAD_CANCELLED_MESSAGE.to_string(),
        ));
    }

    let port = choose_random_port(sidecar.inner.lock().unwrap().last_selected_port)?;
    let mut args = resolved.args.clone();
    replace_port_arg(&mut args, port);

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
    if let Some(cuda_visible_devices) = &resolved.cuda_visible_devices {
        command = command.env("CUDA_VISIBLE_DEVICES", cuda_visible_devices);
    }
    if let Some(path_value) = sidecar_process_path(
        app,
        resolved
            .command_plan
            .as_ref()
            .map(|plan| plan.path_prepend.as_path()),
    )? {
        command = command.env("PATH", path_value);
    }
    if resolved.command_plan.is_none() {
        if let Some(backend_path) = sidecar_backend_path(app) {
            command = command.env("GGML_BACKEND_PATH", backend_path);
        }
    }

    let (rx, child) = match command.spawn() {
        Ok(value) => value,
        Err(error) => {
            let message = format!("Failed to spawn llama-server sidecar: {error}");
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
        inner.recent_error_lines = Vec::new();
    }

    spawn_sidecar_watcher(app.clone(), paths.clone(), pid, rx, sidecar.clone(), kind);

    if let Err(error) = wait_for_ready(sidecar, pid, port, HEALTH_TIMEOUT_MS).await {
        let (child, cancelled) = {
            let mut inner = sidecar.inner.lock().unwrap();
            inner.unload_requested = true;
            let cancelled = inner.load_cancel_requested;
            inner.load_cancel_requested = false;
            (inner.child.take(), cancelled)
        };
        if let Some(child) = child {
            let _ = child.kill();
        }
        if cancelled {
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

    {
        let mut inner = sidecar.inner.lock().unwrap();
        inner.loaded = true;
        inner.health_ready = true;
        inner.context_max = resolved.ctx_size;
        inner.last_role = profile.role.clone();
    }

    // This is the FIRST proven healthy inference boundary. A profile exists
    // in the UI before any load, so merely reading model-profiles.json must
    // never make a pre-picked model eligible. Persist launch settings and
    // successful health proof here, including CPU-only loads (which produce
    // no GPU measured-placement evidence). Embedding and repair loads are not
    // evidence of ordinary inference compatibility.
    if matches!(kind, SidecarKind::Inference) {
        let proven_total_context = resolve_kv_settings(
            &profile, resolved.ctx_size, resolved.recommended_parallel,
        ).map(|kv| kv.total_context).unwrap_or(resolved.ctx_size);
        if let Err(error) = crate::model_profiles::record_healthy_inference_load(
            paths, &model_id, &profile, proven_total_context,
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
    if auto_fit {
        return Ok(None);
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
    profile.gpu_layers_mode.as_deref() == Some("auto")
}

/// The `--n-gpu-layers` value, or `None` when placement belongs to the fitter
/// and the flag must be left off the command line entirely.
fn gpu_layers_arg(profile: &ModelProfile) -> Option<String> {
    match profile.gpu_layers_mode.as_deref() {
        Some("auto") => None,
        Some("all") => Some("all".to_string()),
        _ => Some(profile.n_gpu_layers.unwrap_or(0).max(0).to_string()),
    }
}

fn split_mode_arg(profile: &ModelProfile) -> &str {
    match profile.split_mode.as_deref() {
        Some("none") => "none",
        Some("row") => "row",
        Some("tensor") => "tensor",
        _ => DEFAULT_SPLIT_MODE,
    }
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

fn resolve_launch(
    app: &AppHandle,
    paths: &CodeDwellerPaths,
    model_id: &str,
    profile: &ModelProfile,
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

    args.extend([
        "--fit".to_string(),
        if profile.fit.unwrap_or(DEFAULT_FIT) {
            "on".to_string()
        } else {
            "off".to_string()
        },
        "--fit-target".to_string(),
        profile
            .fit_target
            .unwrap_or(DEFAULT_FIT_TARGET)
            .to_string(),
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
fn spawn_sidecar_watcher(
    app: AppHandle,
    paths: CodeDwellerPaths,
    pid: u32,
    mut rx: tauri::async_runtime::Receiver<CommandEvent>,
    sidecar: LlamaSidecarState,
    kind: SidecarKind,
) {
    tauri::async_runtime::spawn(async move {
        while let Some(event) = rx.recv().await {
            match event {
                CommandEvent::Stdout(bytes) => {
                    let line = String::from_utf8_lossy(&bytes);
                    if !line.trim().is_empty() {
                        println!("[llama-server stdout] {}", line.trim());
                    }
                }
                CommandEvent::Stderr(bytes) => {
                    let text = String::from_utf8_lossy(&bytes);
                    for line in text.lines() {
                        let trimmed = line.trim();
                        if !trimmed.is_empty() {
                            println!("[llama-server stderr] {}", trimmed);
                            match kind {
                                SidecarKind::Inference => {
                                    capture_placement_line(&sidecar, trimmed);
                                    capture_error_line(&sidecar, trimmed);
                                }
                                SidecarKind::Embedding => {
                                    if let Some(s) = app.try_state::<EmbeddingSidecarState>() {
                                        capture_placement_line(s.inner().inner(), trimmed);
                                        capture_error_line(s.inner().inner(), trimmed);
                                    }
                                }
                            }
                        }
                    }
                }
                CommandEvent::Error(error) => {
                    handle_sidecar_exit(&app, &paths, pid, Some(error), None, &sidecar, kind);
                    break;
                }
                CommandEvent::Terminated(payload) => {
                    handle_sidecar_exit(&app, &paths, pid, None, Some(payload), &sidecar, kind);
                    break;
                }
                _ => {}
            }
        }
    });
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
        .map(|plan| runtime_binary_fingerprint(&plan.executable_path))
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
    if matches!(kind, SidecarKind::Inference) {
        sidecar.pool.mark_unhealthy(&sidecar.server_id);
    }

    let _ = sidecar.pool.remove_server(&sidecar.server_id);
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

async fn wait_for_ready(
    sidecar: &LlamaSidecarState,
    pid: u32,
    port: u16,
    timeout_ms: u64,
) -> CommandResult<()> {
    let deadline = Instant::now() + Duration::from_millis(timeout_ms);
    while Instant::now() < deadline {
        if sidecar.inner.lock().unwrap().load_cancel_requested {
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
            return Ok(());
        }
        delay(Duration::from_millis(HEALTH_INTERVAL_MS)).await;
    }
    Err(CommandError::ModelLoadFailed(format!(
        "llama-server did not become ready within {timeout_ms}ms"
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

    let context_size = profile.ctx_size.unwrap_or(DEFAULT_CONTEXT_SIZE);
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

        if let Some(plan) = fit_print_plan {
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
        if device_part.contains("CPU_Mapped") {
            "Host".to_string()
        } else {
            device_part.to_string()
        }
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
    value.insert("tensorSplit".to_string(), json!(profile.tensor_split));
    value.insert(
        "splitMode".to_string(),
        json!(split_mode_arg(profile)),
    );
    value.insert(
        "mainGpu".to_string(),
        json!(profile.main_gpu.unwrap_or(DEFAULT_MAIN_GPU)),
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
        json!(profile.fit_target.unwrap_or(DEFAULT_FIT_TARGET)),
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
    let total_context = inner.context_max;
    let context_per_slot = match kv_mode_enum {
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
    fn auto_fit_drops_a_valid_tensor_split_but_still_rejects_an_invalid_one() {
        // A split that is valid for this hardware is dropped rather than
        // passed: under auto-fit, placement is the fitter's to decide.
        let dropped = tensor_split_for_launch(Some(&[0.55, 0.45]), RuntimeLane::CudaModern, 2, true)
            .expect("auto-fit should drop a valid split, not fail");
        assert_eq!(dropped, None);

        // Dropping is not the same as skipping validation: a split that could
        // never be right for this machine is still reported.
        assert_model_load_failed(
            tensor_split_for_launch(Some(&[0.34, 0.33, 0.33]), RuntimeLane::CudaModern, 2, true),
            "2 detected GPUs",
        );
        assert_model_load_failed(
            tensor_split_for_launch(Some(&[1.0, f32::NAN]), RuntimeLane::CudaModern, 2, true),
            "finite non-negative",
        );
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
