//! Automatic local placement management. Calibration is optional and must
//! never change explicit placement or terminate someone else's inference.
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    fs::{self, File, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::OnceLock,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const PROTOCOL: &str = "graph-placement-observed-v4";
const HISTORY_WINDOW: usize = 32;
// Legacy aggregate receipts had three completed samples and no raw pairs.
const MAX_JSON: u64 = 4 * 1024 * 1024;
const MAX_LOG: u64 = 32 * 1024 * 1024;

// All local sidecar launches share this admission gate through calibration
// and startup readiness. Resident inference never holds it.
pub(crate) static LAUNCH_GATE: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static ATTEMPT_GATE: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[derive(Clone, Debug)]
pub(crate) struct Launch {
    pub executable: PathBuf,
    pub cwd: PathBuf,
    pub path_env: Option<String>,
    pub cuda_visible_devices: Option<String>,
    pub args: Vec<String>,
    pub state: PathBuf,
}

#[derive(Clone, Debug)]
pub(crate) struct Prepared {
    pub state: PathBuf,
    pub prompt: u32,
    pub generate: u32,
    ram: Option<(String, Vec<u32>)>,
    ram_mode: Option<(String, u64)>,
    // Only explicitly authorized Recommended context may override --ctx-size.
    recommended_context: Option<u32>,
    expected_pipeline: Option<bool>,
    expected_cpu_layers: u32,
    host_model_mib: Option<f64>,
    file_backed_model_bytes: Option<u64>,
    gpu_model_mib: Vec<f64>,
    allocation_pci: Vec<crate::sidecar::PciId>,
}

impl Prepared {
    pub(crate) fn environment(&self) -> [(String, String); 4] {
        [
            ("LLAMA_FIT_GRAPH_PLACEMENT".into(), if self.ram.is_some() { "0" } else { "1" }.into()),
            (
                "LLAMA_FIT_CACHE_DIR".into(),
                self.state.join("profiles").to_string_lossy().into_owned(),
            ),
            ("LLAMA_FIT_WORKLOAD_PROMPT".into(), self.prompt.to_string()),
            (
                "LLAMA_FIT_WORKLOAD_GENERATE".into(),
                self.generate.to_string(),
            ),
        ]
    }

    pub(crate) fn apply_ram_args(&self, args: &mut Vec<String>) -> Result<(), String> {
        self.apply_ram_args_with_host(args, host_available_bytes())
    }

    fn apply_ram_args_with_host(&self, args: &mut Vec<String>, host_available: Option<u64>) -> Result<(), String> {
        let mut next=args.clone();
        self.apply_selected_args(&mut next,host_available)?;
        *args=next;
        Ok(())
    }

    fn apply_selected_args(&self, args: &mut Vec<String>, host_available: Option<u64>) -> Result<(), String> {
        if let Some(context)=self.recommended_context {
            let index=args.iter().position(|a|canonical_flag(a)=="--ctx-size").ok_or("missing context argument")?;
            *args.get_mut(index+1).ok_or("missing context value")?=context.to_string();
        }
        if let Some((_, split)) = &self.ram {
            if let Some(enabled) = self.expected_pipeline {
                set_value_arg(args, "--pipeline-parallelism", if enabled {"enabled"} else {"disabled"});
            }
            if let Some((mode, required)) = &self.ram_mode {
                if !host_available.is_some_and(|n| n >= *required) {
                    return Err("Available system memory changed after adaptive mmap calibration.".into());
                }
                let index = args.iter().position(|a| a == "--load-mode").ok_or("Missing explicit model loading mode")?;
                let current = args.get_mut(index+1).ok_or("Missing model loading mode value")?;
                if !matches!((current.as_str(),mode.as_str()), ("none","mmap") | ("mmap","none") | ("none","none") | ("mmap","mmap")) {
                    return Err("Adaptive mmap selection no longer matches the requested loading mode.".into());
                }
                *current = mode.clone();
            }
            // Reproduce the measured partial load, rather than asking the
            // native full-GPU fitter to reinterpret it.
            if let Some(index) = args.iter().position(|a| a == "--fit") {
                args[index + 1] = "off".into();
            }
            set_value_arg(args, "--n-gpu-layers", &split.iter().sum::<u32>().to_string());
            set_value_arg(args, "--tensor-split", &split_arg(split));
            set_value_arg(args, "--fit-target", "0");
        }
        Ok(())
    }

    pub(crate) fn ram_key(&self) -> Option<&str> {
        self.ram.as_ref().map(|(key, _)| key.as_str())
    }

    pub(crate) fn recommended_context(&self)->Option<u32> { self.recommended_context }

    pub(crate) fn selected_split(&self)->&[u32] {
        self.ram.as_ref().map(|(_,split)|split.as_slice()).unwrap_or(&[])
    }

    pub(crate) fn expected_pipeline(&self)->Option<bool> { self.expected_pipeline }

    pub(crate) fn expected_cpu_layers(&self)->u32 { self.expected_cpu_layers }

    pub(crate) fn host_model_mib(&self)->Option<f64> { self.host_model_mib }
    pub(crate) fn file_backed_model_bytes(&self)->Option<u64> { self.file_backed_model_bytes }

    pub(crate) fn expected_gpu_model_mib(&self)->&[f64] { &self.gpu_model_mib }

    pub(crate) fn allocation_pci(&self)->&[crate::sidecar::PciId] { &self.allocation_pci }

    pub(crate) fn selected_candidate(&self,args:&[String])->Option<AdaptiveCandidate> {
        let context=self.recommended_context.or_else(||args.windows(2)
            .find(|p|canonical_flag(&p[0])=="--ctx-size").and_then(|p|p[1].parse().ok()))?;
        Some(AdaptiveCandidate{context,split:self.selected_split().to_vec(),
            mmap:self.ram_mode.as_ref()?.0.clone(),pipeline:Some(self.expected_pipeline?)})
    }
}

#[derive(Deserialize)]
struct Capability {
    schema: u32,
    protocol: String,
    files: HashMap<String, String>,
    #[serde(default,rename="retainedAllocationProof")]
    retained_allocation_proof: bool,
    #[serde(default,rename="retainedPipelineBatch")]
    retained_pipeline_batch: bool,
    #[serde(default,rename="retainedInteractiveComparison")]
    retained_interactive_comparison: bool,
    #[serde(default,rename="retainedVisionExecution")]
    retained_vision_execution: bool,
}

fn retained_proof_capability(marker:&Capability)->bool {
    marker.schema==1 && marker.protocol=="context-calibration-v8"
        && marker.retained_allocation_proof && marker.retained_pipeline_batch && marker.retained_interactive_comparison && marker.retained_vision_execution
}

fn read_json<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    let file = File::open(path).ok()?;
    if file.metadata().ok()?.len() > MAX_JSON {
        return None;
    }
    serde_json::from_reader(file.take(MAX_JSON + 1)).ok()
}

fn write_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let dir = path
        .parent()
        .ok_or_else(|| io::Error::other("no state directory"))?;
    fs::create_dir_all(dir)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir)?;
    serde_json::to_writer(temp.as_file_mut(), value)?;
    temp.as_file_mut().flush()?;
    temp.as_file().sync_all()?;
    // A Windows reader (including a diagnostic reader or antivirus) can
    // briefly deny replacement even though the complete new JSON is synced.
    // Keep the same temporary file and retry the atomic replacement. Never
    // delete/truncate the old receipt to work around a sharing violation.
    for attempt in 0..=10 {
        match temp.persist(path) {
            Ok(_) => return Ok(()),
            Err(e) if cfg!(windows) && attempt < 10
                && matches!(e.error.raw_os_error(), Some(5 | 32 | 33)) => {
                temp = e.file;
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return Err(e.error),
        }
    }
    unreachable!("bounded atomic replacement loop returns")
}

fn try_lock(path: &Path) -> Option<File> {
    fs::create_dir_all(path.parent()?).ok()?;
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .ok()?;
    file.try_lock().ok()?;
    Some(file)
}

fn valid_key(key: &str) -> bool {
    key.len() == 64
        && key
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
}

pub(crate) fn hash_file(path: &Path) -> Option<String> {
    let mut file = File::open(path).ok()?;
    // Runtime manifests cover hundreds of MiB of DLLs. Use the optimized
    // SHA-256 implementation already shipped by rustls, even in debug builds.
    // Keep full content verification rather than trusting timestamps or sizes.
    let mut hash = ring::digest::Context::new(&ring::digest::SHA256);
    let mut bytes = [0; 64 * 1024];
    loop {
        let n = file.read(&mut bytes).ok()?;
        if n == 0 {
            break;
        }
        hash.update(&bytes[..n]);
    }
    Some(hash.finish().as_ref().iter().map(|byte| format!("{byte:02x}")).collect())
}

fn runtime_supported(launch: &Launch) -> bool {
    if !cfg!(windows) || launch.executable != launch.cwd.join("llama-server.exe") {
        return false;
    }
    let Some(marker): Option<Capability> = read_json(&launch.cwd.join("placement-management.json"))
    else {
        return false;
    };
    marker.schema == 1
        && marker.protocol == PROTOCOL
        && [
            "llama-common.dll",
            "llama-server-impl.dll",
            "llama-server.exe",
        ]
        .iter()
        .all(|name| {
            marker.files.get(*name).is_some_and(|expected| {
                valid_key(expected) && hash_file(&launch.cwd.join(name)).as_ref() == Some(expected)
            })
        })
}

#[derive(Debug)]
struct Eligible {
    context: u32,
    request_context: u32,
    private_args: Vec<String>,
    draft: bool,
    mtp: bool,
    pipeline_parallelism: Option<bool>,
}

fn canonical_flag(flag: &str) -> &str {
    match flag {
        "-m" => "--model",
        "-c" => "--ctx-size",
        "-np" => "--parallel",
        "-ngl" | "--gpu-layers" => "--n-gpu-layers",
        "-fit" => "--fit",
        "-sm" => "--split-mode",
        "-lv" | "--verbosity" => "--log-verbosity",
        "-b" => "--batch-size",
        "-ub" => "--ubatch-size",
        "-fitt" => "--fit-target",
        "-fitc" => "--fit-ctx",
        "-fa" => "--flash-attn",
        "-ctk" => "--cache-type-k",
        "-ctv" => "--cache-type-v",
        "-t" => "--threads",
        "-tb" => "--threads-batch",
        "-s" => "--seed",
        "-lzm" => "--lazy-mode",
        _ => flag,
    }
}

fn gguf_architecture(args: &[String]) -> Option<String> {
    let model = args.windows(2).find(|pair| canonical_flag(&pair[0]) == "--model")?.get(1)?;
    crate::gguf::read_model_info(Path::new(model))?.architecture
}

fn native_architecture_matches_gguf(args: &[String], reported: &str) -> bool {
    !reported.is_empty() && gguf_architecture(args).is_some_and(|actual| actual == reported)
}

fn eligible(args: &[String], environment_override: bool) -> Option<Eligible> {
    if environment_override {
        return None;
    }
    let value_flags = [
        "--model",
        "--ctx-size",
        "--parallel",
        "--n-gpu-layers",
        "--fit",
        "--fit-target",
        "--fit-ctx",
        "--split-mode",
        "--batch-size",
        "--ubatch-size",
        "--flash-attn",
        "--cache-type-k",
        "--cache-type-v",
        "--threads",
        "--threads-batch",
        "--cache-ram",
        "--cache-reuse",
        "--seed",
        "--load-mode",
        "--lazy-mode",
        "--lookup-cache-ram-mib",
        "--lookup-cache-gpu-mib",
        "--spec-type",
        "--spec-draft-model",
        "--spec-draft-ngl",
        "--spec-draft-n-max",
        "--spec-draft-n-min",
        "--spec-draft-p-min",
        "--spec-draft-p-split",
        "--spec-draft-n-ubatch",
        "--spec-draft-type-k",
        "--spec-draft-type-v",
        "--spec-ngram-mod-n-match",
        "--spec-ngram-mod-n-min",
        "--spec-ngram-mod-n-max",
        "--mmproj",
        "--mmproj-device",
        "--ctx-checkpoints",
        "--checkpoint-min-step",
        "--host",
        "--port",
        "--log-verbosity",
        "--pipeline-parallelism",
        "--api-key",
        "--cors-origins",
    ];
    let switches = [
        "--no-ui",
        "--ui",
        "--webui",
        "--no-webui",
        "--no-agent",
        "--no-ui-mcp-proxy",
        "--no-webui-mcp-proxy",
        "--no-warmup",
        "--warmup",
        "--kv-unified",
        "--no-kv-unified",
        "--cache-prompt",
        "--no-cache-prompt",
        "--cache-idle-slots",
        "--no-cache-idle-slots",
        "--perf",
        "--no-perf",
        "--metrics",
        "--no-mmap",
        "--mmap",
        "--mlock",
    ];
    let private_values = [
        "--host",
        "--port",
        "--log-verbosity",
        "--api-key",
        "--cors-origins",
    ];
    let private_switches = ["--ui", "--no-ui", "--webui", "--no-webui"];
    let mut values = HashMap::new();
    let mut private_args = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let flag = canonical_flag(&args[i]);
        if switches.contains(&flag) {
            if !private_switches.contains(&flag) {
                private_args.push(args[i].clone());
            }
            i += 1;
            continue;
        }
        if !value_flags.contains(&flag) || i + 1 >= args.len() {
            return None;
        }
        if values.insert(flag, args[i + 1].as_str()).is_some() {
            return None;
        }
        if !private_values.contains(&flag) {
            private_args.extend_from_slice(&args[i..i + 2]);
        }
        i += 2;
    }
    let value = |flag, default| values.get(flag).copied().unwrap_or(default);
    let ram_cache: u32 = value("--lookup-cache-ram-mib","0").parse().ok()?;
    let gpu_cache: u32 = value("--lookup-cache-gpu-mib","0").parse().ok()?;
    if ram_cache>i32::MAX as u32 || gpu_cache>i32::MAX as u32 || (value("--lazy-mode","auto")=="hybrid")!=(ram_cache>0 || gpu_cache>0) {return None;}
    let context: u32 = value("--ctx-size", "0").parse().ok()?;
    let pipeline_parallelism = match value("--pipeline-parallelism", "auto") {
        "auto" => None,
        "enabled" => Some(true),
        "disabled" => Some(false),
        _ => return None,
    };
    let parallel: u32 = value("--parallel", "1").parse().ok()?;
    let request_context = if args.iter().any(|a| a == "--no-kv-unified") {
        context / parallel.max(1)
    } else { context };
    if context < 256
        || parallel == 0 || request_context < 256
        || value("--log-verbosity", "3").parse::<u32>().ok()? < 3
        || value("--fit", "on") != "on"
        || !matches!(value("--lazy-mode", "auto"), "auto" | "on" | "off" | "ram" | "ssd" | "hybrid")
        || value("--split-mode", "layer") != "layer"
        || !matches!(value("--n-gpu-layers", "auto"), "auto" | "-1")
        || !matches!(
            value("--host", "127.0.0.1"),
            "127.0.0.1" | "localhost" | "::1"
        )
    {
        return None;
    }
    let local_file = |s: &str| Path::new(s).is_absolute() && Path::new(s).is_file();
    if !local_file(value("--model", "")) {
        return None;
    }
    if values.get("--mmproj").is_some_and(|p| !local_file(p)) { return None; }
    let types: Vec<_> = value("--spec-type", "none").split(',').collect();
    let draft_type = types.iter().any(|t| matches!(*t, "draft-simple" | "draft-eagle3" | "draft-dflash" | "draft-dflash2" | "draft-dspark" | "draft-lilicorr"));
    let mtp = types.contains(&"draft-mtp");
    let draft = values.contains_key("--spec-draft-model");
    if types.iter().any(|t| !matches!(*t, "none" | "draft-simple" | "draft-eagle3" | "draft-dflash" | "draft-dflash2" | "draft-dspark" | "draft-lilicorr" | "draft-mtp" | "ngram-simple" | "ngram-map-k" | "ngram-map-k4v" | "ngram-mod" | "ngram-cache"))
        || (draft_type && mtp) || (draft_type && !draft) || (draft && !draft_type && !mtp)
        || (draft && !local_file(value("--spec-draft-model", ""))) {
        return None;
    }
    Some(Eligible {
        context,
        request_context,
        private_args,
        draft,
        mtp,
        pipeline_parallelism,
    })
}

fn has_environment_override() -> bool {
    std::env::vars_os().any(|(name, _)| {
        let n = name.to_string_lossy().to_ascii_uppercase();
        n.starts_with("LLAMA_ARG_") || n.starts_with("LLAMA_FIT_")
    })
}

fn host_available_bytes() -> Option<u64> {
    #[cfg(windows)]
    {
        use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
        let mut m: MEMORYSTATUSEX = unsafe { std::mem::zeroed() };
        m.dwLength = std::mem::size_of::<MEMORYSTATUSEX>() as u32;
        (unsafe { GlobalMemoryStatusEx(&mut m) } != 0).then_some(m.ullAvailPhys.min(m.ullAvailPageFile))
    }
    #[cfg(not(windows))]
    { None }
}

// Retained-weight allocation screens are advisory and cannot authorize a final load.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ContextCandidate {
    pub context: u32,
    pub cache_k: String,
    pub cache_v: String,
    pub unified: bool,
    pub host_extra_bytes: u64,
    #[serde(default,skip_serializing_if="Option::is_none")]
    pub pipeline: Option<bool>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct ContextBatchPlan {
    schema: u32,
    args: Vec<String>,
    candidates: Vec<ContextCandidate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    prompt_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    probe: Option<RetainedProbeSpec>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all="camelCase")]
struct RetainedProbeSpec {
    devices: Vec<RetainedDeviceBudget>,
    #[serde(skip_serializing_if="Option::is_none")]
    refine_alignment: Option<u32>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    interactive:Option<InteractiveRequest>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all="camelCase")]
struct InteractiveRequest {
    historical_contexts:Vec<u32>,
    prompt_tokens:u32,
    generated_tokens:u32,
    workload:[u32;2],
    #[serde(skip_serializing_if="Option::is_none")]
    incumbent_seconds:Option<f64>,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all="camelCase")]
struct RetainedDeviceBudget {
    name: String,
    pci: String,
    dedicated_free: u64,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
struct RetainedAllocation {
    name: String,
    pci: String,
    model_bytes: u64,
    context_bytes: u64,
    compute_bytes: u64,
    #[serde(default,skip_serializing_if="Option::is_none")]
    projector_bytes: Option<u64>,
}
impl RetainedAllocation {
    fn lower_bound(&self)->Option<u64>{
        self.model_bytes.checked_add(self.context_bytes)?.checked_add(self.compute_bytes)?.checked_add(self.projector_bytes.unwrap_or(0))
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ContextScreen {
    pub context: u32,
    pub cache_k: String,
    pub cache_v: String,
    pub unified: bool,
    pub status: String,
    pub slot_context: Option<u32>,
    pub init_seconds: Option<f64>,
    pub prefill_seconds: Option<f64>,
    pub decode_seconds: Option<f64>,
    pub free_seconds: Option<f64>,
    pub free_before: Option<Vec<u64>>,
    pub free_allocated: Option<Vec<u64>>,
    pub free_executed: Option<Vec<u64>>,
    pub free_after: Option<Vec<u64>>,
    pub tokens: Option<Vec<i32>>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    mtp: Option<MtpScreen>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    pipeline: Option<bool>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    requested_pipeline: Option<bool>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    draft_pipeline: Option<bool>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    allocation: Option<Vec<RetainedAllocation>>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    host_allocation: Option<u64>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    file_backed_lookup_bytes: Option<u64>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    file_backed_model_bytes: Option<u64>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    effective_batch: Option<u32>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    effective_ubatch: Option<u32>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    projector_retained: Option<bool>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    projector_geometry: Option<Value>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    projector_host_bytes: Option<u64>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    kv_allocation_failure: Option<bool>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
struct MtpScreen {
    shared_weights: bool,
    draft_context: u32,
    draft_slot_context: u32,
    draft_slots: u32,
    draft_cache_k: String,
    draft_cache_v: String,
    proposed: u32,
    accepted: u32,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ContextBatchResult {
    schema: u32,
    pub architecture: String,
    pub native_context: u32,
    pub weight_loads: u32,
    #[serde(default,skip_serializing_if="Option::is_none")]
    pub draft_weight_loads: Option<u32>,
    pub weight_seconds: f64,
    pub prompt_tokens: u32,
    pub generated_tokens: u32,
    pub rows: Vec<ContextScreen>,
    // Validate each independent sample only after its own feasibility row.
    // A malformed comparison must not discard a good earlier screen or sample.
    #[serde(default,skip_serializing_if="Vec::is_empty")]
    comparisons:Vec<Value>,
    #[serde(default,skip_serializing_if="Option::is_none")]
    interrupted:Option<String>,
}

// Protocol v7 extends the retained-weight worker to keep the actual vision
// projector and exercise the real benchmark's prefill size. Its 16-token
// results remain allocation screens, never complete performance rankings.
// The proof-capable retained worker reports actual effective batch geometry,
// including native context-dependent clamping. Do not exclude small contexts
// merely because the configured logical batch is larger.
fn retained_context_compatible(args:&[String],context:u32,unified:bool,prompt_tokens:u32)->bool {
    let arg=|flag:&str|args.windows(2).find(|p|canonical_flag(&p[0])==flag).and_then(|p|p[1].parse::<u32>().ok());
    let (Some(parallel),Some(batch),Some(ubatch))=(arg("--parallel"),arg("--batch-size"),arg("--ubatch-size")) else{return false;};
    if parallel==0 || batch==0 || ubatch==0 || ubatch>batch{return false;}
    let slot=if unified{context}else{
        if context%parallel!=0{return false;}
        context/parallel
    };
    slot>=prompt_tokens.saturating_add(16)
}
fn retained_context_plan(launch:&Launch,split:&[u32],devices:&[String],candidates:&[ContextCandidate],prompt_tokens:u32)->Option<ContextBatchPlan> {
    if !(128..=16384).contains(&prompt_tokens) {return None;}
    let args=context_worker_args(launch,split,devices,candidates)?;
    if candidates.iter().any(|c|!retained_context_compatible(&args,c.context,c.unified,prompt_tokens)){return None;}
    Some(ContextBatchPlan{schema:5,args,candidates:candidates.to_vec(),prompt_tokens:Some(prompt_tokens),probe:None})
}

fn context_worker_args(launch: &Launch, split: &[u32], devices: &[String], candidates: &[ContextCandidate]) -> Option<Vec<String>> {
    let e = eligible(&launch.args, has_environment_override())?;
    if (e.draft && !e.mtp) || candidates.is_empty()
        || devices.is_empty() || devices.len() != split.len() || devices.len() > 8
        || devices.iter().collect::<HashSet<_>>().len() != devices.len()
        || devices.iter().any(|d| !d.strip_prefix("CUDA").is_some_and(|s| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())))
    { return None; }
    let layers = split.iter().try_fold(0u32, |a, &b| a.checked_add(b))?;
    if layers == 0 || layers > i32::MAX as u32 { return None; }
    let cache_types = ["f32","f16","bf16","f8_e4m3","q8_0","q4_0","q4_1","iq4_nl","q5_0","q5_1"];
    if candidates.iter().any(|c| c.context < 256 || c.context > i32::MAX as u32
        || !cache_types.contains(&c.cache_k.as_str()) || !cache_types.contains(&c.cache_v.as_str())) { return None; }
    let mut args = Vec::new();
    let mut seen = HashSet::new();
    let mut i = 0;
    let mut parallel = 0u32;
    while i < e.private_args.len() {
        let flag = canonical_flag(&e.private_args[i]);
        if !seen.insert(flag.to_owned()) { return None; }
        match flag {
            "--no-warmup" | "--no-perf" => { args.push(flag.to_owned()); i += 1; }
            // These are server-only controls, or fields explicitly replaced
            // by a candidate. Do not silently strip any other runtime option.
            "--kv-unified" | "--no-kv-unified" | "--cache-prompt" | "--no-cache-prompt"
            | "--cache-idle-slots" | "--no-cache-idle-slots" => { i += 1; }
            "--ctx-size" | "--cache-type-k" | "--cache-type-v" | "--fit" | "--fit-target"
            | "--n-gpu-layers" | "--cache-ram" | "--cache-reuse" => { i += 2; }
            "--spec-type" if e.private_args.get(i+1).is_some_and(|s| s == "none") => { i += 2; }
            // Embedded MTP shares target weights but requires a separate native context.
            "--spec-type" if e.mtp && e.private_args.get(i+1).is_some_and(|s|s=="draft-mtp") => {
                args.extend([flag.to_owned(),e.private_args.get(i+1)?.clone()]);
                i+=2;
            }
            "--spec-draft-n-max" | "--spec-draft-n-min" | "--spec-draft-p-min" | "--spec-draft-p-split"
            | "--spec-draft-n-ubatch" | "--spec-draft-type-k" | "--spec-draft-type-v"
            | "--spec-draft-model" | "--spec-draft-ngl" if e.mtp => {
                args.extend([flag.to_owned(),e.private_args.get(i+1)?.clone()]);
                i+=2;
            }
            "--mmproj" | "--mmproj-device" => {
                args.extend([flag.to_owned(),e.private_args.get(i+1)?.clone()]);
                i+=2;
            }
            "--model" | "--parallel" | "--batch-size" | "--ubatch-size" | "--threads"
            | "--threads-batch" | "--flash-attn" | "--load-mode" | "--lazy-mode" | "--lookup-cache-ram-mib" | "--lookup-cache-gpu-mib" | "--split-mode"
            | "--pipeline-parallelism" => {
                let value = e.private_args.get(i+1)?;
                if flag == "--load-mode" && !matches!(value.as_str(), "none" | "mmap") { return None; }
                if flag == "--parallel" { parallel = value.parse().ok()?; }
                args.extend([flag.to_owned(), value.clone()]);
                i += 2;
            }
            _ => return None,
        }
    }
    if parallel == 0 || parallel > 16
        || !["--model","--parallel","--batch-size","--ubatch-size","--flash-attn","--load-mode","--split-mode","--no-warmup"].iter().all(|s| seen.contains(*s))
        || candidates.iter().any(|c| !c.unified && c.context % parallel != 0)
    { return None; }
    args.extend(["--fit".into(), "off".into(), "--n-gpu-layers".into(), layers.to_string(),
        "--tensor-split".into(), split_arg(split), "--device".into(), devices.join(",")]);
    Some(args)
}

// Return only a midpoint supported by an actual comparable effective-pipeline
// bracket. Auto OOM has no final pipeline and cannot bound an explicit state.
fn retained_refinement_midpoint(rows:&[ContextScreen],alignment:u32,plan:&ContextBatchPlan)->Option<(u32,Option<bool>)>{
    if alignment==0{return None;}
    let arg=|flag:&str|plan.args.windows(2).find(|p|p[0]==flag).map(|p|p[1].as_str());
    let batch=arg("--batch-size").and_then(|s|s.parse::<u32>().ok());
    let ubatch=arg("--ubatch-size").and_then(|s|s.parse::<u32>().ok());
    let mtp=arg("--spec-type")==Some("draft-mtp");
    let lows=rows.iter().filter(|r|matches!(r.status.as_str(),"screened"|"equivalent"))
        .filter_map(|r|r.pipeline.map(|p|(r,p))).collect::<Vec<_>>();
    let preferred=lows.iter().max_by_key(|(r,p)|(r.requested_pipeline.is_none(),*p,r.context))?.1;
    // Match the qualified worker: exhaust the preferred effective state's
    // comparable bracket, then refine the other state. Never turn an Auto
    // OOM into an explicit-pipeline allocation bound.
    for pipeline in [preferred,!preferred] {
        let Some(low)=lows.iter().filter(|(_,p)|*p==pipeline).map(|(r,_)|*r).fold(None,|best:Option<&ContextScreen>,r|Some(best.filter(|b|b.context>=r.context).unwrap_or(r))) else{continue;};
        let hi=rows.iter().filter(|r|r.context>low.context && match r.status.as_str(){
            "allocation_exceeds_dedicated"|"execution_oom"=>r.pipeline==Some(pipeline)
                && r.effective_batch==low.effective_batch && r.effective_ubatch==low.effective_ubatch
                && (!mtp || r.draft_pipeline==low.draft_pipeline),
            "allocation_oom"|"equivalent_kv_oom"=>r.requested_pipeline==Some(pipeline)
                && batch.is_some_and(|b|low.context>=b && low.effective_batch==Some(b))
                && low.effective_ubatch==ubatch && (!mtp || r.draft_pipeline==low.draft_pipeline),
            _=>false,
        }).min_by_key(|r|r.context);
        let Some(high)=hi else{continue;};
        let hi=high.context;
        let span=hi-low.context;
        if span<=alignment{continue;}
        let midpoint=low.context+span/alignment/2*alignment;
        let mut offset:Option<u64>=None;
        if high.status=="allocation_exceeds_dedicated" {
            if let (Some(a),Some(b),Some(probe))=(&low.allocation,&high.allocation,&plan.probe) {
                if a.len()==b.len() && a.len()==probe.devices.len() {
                    for ((l,h),budget) in a.iter().zip(b).zip(&probe.devices) {
                        if l.pci!=h.pci || l.model_bytes!=h.model_bytes || l.projector_bytes.unwrap_or(0)!=h.projector_bytes.unwrap_or(0) {continue;}
                        let (Some(a),Some(b))=(l.lower_bound(),h.lower_bound()) else{continue;};
                        let available=budget.dedicated_free;
                        if b<=a || b<=available || a>available {continue;}
                        let Some(n)=(available-a).checked_mul(u64::from(span)) else{continue;};
                        let o=n/(b-a)/u64::from(alignment)*u64::from(alignment);
                        if o<u64::from(span){offset=Some(offset.map_or(o,|p|p.min(o)));}
                    }
                }
            }
        }
        let proposal=offset.map_or(midpoint,|o|low.context+o.max(u64::from(alignment)) as u32);
        for mid in [proposal,midpoint] {
            if mid>low.context && mid<hi && !rows.iter().any(|r|r.context==mid && r.requested_pipeline==Some(pipeline)){
                return Some((mid,Some(pipeline)));
            }
        }
    }
    None
}

struct ContextBatchValidation {
    /// Only these completed, independently checked rows may be consumed.
    validated_rows:usize,
    issue:Option<String>,
}

// A retained projector's allocated buffers alone do not prove vision execution.
// The model's native warmup shape is recorded with the actual encoded token count.
fn valid_projector_execution_geometry(geometry:Option<&Value>)->bool {
    let Some(g)=geometry else{return false;};
    match (g.get("visionSize").and_then(Value::as_u64),g.get("visionProbeTokens").and_then(Value::as_u64)) {
        (Some(0),Some(0))=>true, // projector without vision input
        (Some(size),Some(tokens))=>size>0 && tokens>0,
        _=>false,
    }
}

fn valid_context_batch(result: &ContextBatchResult, plan: &ContextBatchPlan, devices: usize) -> ContextBatchValidation {
    let invalid=|validated_rows,reason:&str|ContextBatchValidation{validated_rows,issue:Some(reason.to_owned())};
    let positive = |v: Option<f64>| v.is_some_and(|n| n.is_finite() && n > 0.0);
    let memory = |v: &Option<Vec<u64>>| v.as_ref().is_some_and(|v| v.len() == devices);
    let arg=|flag:&str|plan.args.windows(2).find(|a|a[0]==flag).map(|a|a[1].as_str());
    let parallel=arg("--parallel").and_then(|a|a.parse::<u32>().ok()).unwrap_or(0);
    let mtp=arg("--spec-type")==Some("draft-mtp");
    let draft_cache=|flag:&str|arg(flag).unwrap_or("f16");
    let external_mtp=mtp && arg("--spec-draft-model").is_some();
    let Some(proof)=plan.probe.as_ref() else{return invalid(0,"missing PCI-mapped dedicated allocation budget");};
    let refine=proof.refine_alignment;
    let Some(first)=plan.candidates.first() else{return invalid(0,"empty retained request");};
    if plan.schema!=5 || result.schema!=5 || !native_architecture_matches_gguf(&plan.args,&result.architecture)
        || result.weight_loads!=1 || result.draft_weight_loads!=external_mtp.then_some(1) || !positive(Some(result.weight_seconds))
        || Some(result.prompt_tokens)!=plan.prompt_tokens || result.generated_tokens!=16 || parallel==0
        || result.rows.is_empty() {return invalid(0,"retained receipt identity/workload mismatch");}
    if let Some(request)=&proof.interactive {
        if [request.prompt_tokens,request.generated_tokens]!=INTERACTIVE_SHAPE
            || request.workload==[0,0] || request.incumbent_seconds.is_some_and(|n|!n.is_finite() || n<=0.)
            || request.historical_contexts.iter().any(|n|!plan.candidates.iter().any(|c|c.context==*n)){
            return invalid(0,"invalid interactive comparison request");
        }
    }else if !result.comparisons.is_empty(){
        return invalid(0,"unrequested retained comparisons");
    }
    let Some(names)=arg("--device") else{return invalid(0,"missing device argument");};
    if proof.devices.len()!=devices || names.split(',').ne(proof.devices.iter().map(|d|d.name.as_str())) {
        return invalid(0,"retained device order mismatch");
    }
    let ids:Option<HashSet<_>>=proof.devices.iter().map(|d|crate::sidecar::parse_pci_id(&d.pci)).collect();
    if ids.is_none_or(|ids|ids.len()!=devices){return invalid(0,"invalid retained PCI identities");}
    if let Some(alignment)=refine {
        if Some(alignment)!=256u32.checked_mul(if first.unified{1}else{parallel})
            || plan.candidates.iter().any(|c|c.cache_k!=first.cache_k || c.cache_v!=first.cache_v || c.unified!=first.unified || c.context%alignment!=0)
            || plan.candidates.iter().map(|c|(c.context,c.pipeline)).collect::<HashSet<_>>().len()!=plan.candidates.len(){
            return invalid(0,"invalid retained refinement geometry");
        }
    }
    // Interactive discovery executes Auto first, preserving order within
    // each request class. Noninteractive historical receipts keep their
    // original ordering.
    let mut ordered=plan.candidates.iter().collect::<Vec<_>>();
    if proof.interactive.is_some(){ordered.sort_by_key(|c|c.pipeline.is_some());}
    let mut recovery_rings=HashSet::new();
    for (i,r) in result.rows.iter().enumerate(){
        let c=if let Some(&c)=ordered.get(i){c}else{
            let Some(alignment)=refine else{return invalid(i,"unexpected extra retained row");};
            if retained_refinement_midpoint(&result.rows[..i],alignment,plan)!=Some((r.context,r.requested_pipeline)){
                return invalid(i,"retained refinement disagrees with observed bracket");
            }
            first
        };
        let requested_pipeline=if i<plan.candidates.len(){c.pipeline}else{r.requested_pipeline};
        if r.requested_pipeline!=requested_pipeline {return invalid(i,"requested pipeline mismatch");}
        let slots=if c.unified {1}else{parallel};
        if (i<plan.candidates.len() && r.context!=c.context) || r.context%slots!=0 || r.context/slots>result.native_context
            || r.context/slots<result.prompt_tokens.saturating_add(result.generated_tokens)
            || r.cache_k!=c.cache_k || r.cache_v!=c.cache_v || r.unified!=c.unified{
            return invalid(i,"retained context or KV geometry mismatch");
        }
        // A deferred ring is merely a scheduling decision. Validate the
        // reason from this exact prefix; it carries no feasibility or rate.
        let below_larger=proof.interactive.as_ref().is_some_and(|request|
            i<ordered.len() && !request.historical_contexts.contains(&c.context)
                && result.rows[..i].iter().any(|p|matches!(p.status.as_str(),"screened"|"equivalent")
                    && p.context>c.context && (p.requested_pipeline==c.pipeline ||
                        (c.pipeline.is_some() && p.requested_pipeline.is_none() && p.pipeline==c.pipeline))
                    && p.cache_k==c.cache_k && p.cache_v==c.cache_v && p.unified==c.unified));
        let can_defer=below_larger && !recovery_rings.insert((c.cache_k.clone(),c.cache_v.clone(),c.unified,c.pipeline));
        if r.status=="deferred_ring" && !can_defer {
            return invalid(i,"deferred ring lacks a larger verified screen and prior recovery ring");
        }
        if r.kv_allocation_failure.is_some() && (r.status!="allocation_oom" || r.kv_allocation_failure!=Some(true)){
            return invalid(i,"KV allocation failure witness must be a real failed constructor");
        }
        let mtp_valid=match (&r.mtp,mtp,r.status.as_str()){
            (Some(d),true,"screened")=>d.shared_weights==!external_mtp && d.draft_context==r.context
                && d.draft_slot_context==r.context/slots && d.draft_slots==parallel
                && d.draft_cache_k==draft_cache("--spec-draft-type-k") && d.draft_cache_v==draft_cache("--spec-draft-type-v")
                && d.proposed>0 && d.accepted<=d.proposed && d.accepted<=result.generated_tokens,
            (None,true,"screened")=>false,
            (None,_,_)=>true,
            _=>false,
        };
        if !mtp_valid{return invalid(i,"retained MTP execution proof mismatch");}
        let allocated=matches!(r.status.as_str(),"screened"|"equivalent"|"allocation_exceeds_dedicated"|"execution_oom"|"media_execution_failed");
        if allocated{
            let (Some(a),Some(batch),Some(ubatch),Some(pipeline))=(&r.allocation,r.effective_batch,r.effective_ubatch,r.pipeline) else{return invalid(i,"missing retained allocation proof");};
            let (Some(config_batch),Some(config_ubatch))=(arg("--batch-size").and_then(|a|a.parse::<u32>().ok()),arg("--ubatch-size").and_then(|a|a.parse::<u32>().ok())) else{return invalid(i,"missing configured batch geometry");};
            if a.len()!=devices || r.host_allocation.is_none() || batch==0 || ubatch==0
                || (arg("--load-mode")==Some("none") && r.file_backed_model_bytes.is_some_and(|b|b!=0))
                || (matches!(arg("--lazy-mode"),Some("ram"|"off")) && r.file_backed_lookup_bytes.is_some_and(|b|b!=0))
                || (arg("--lazy-mode")==Some("hybrid") && !r.file_backed_lookup_bytes.is_some_and(|b|b>0))
                || (batch!=config_batch && batch!=config_batch.min(r.context)) || ubatch!=config_ubatch.min(batch)
                || requested_pipeline.is_some_and(|v|v!=pipeline)
                || (mtp!=r.draft_pipeline.is_some()) || requested_pipeline.is_some_and(|v|r.draft_pipeline.is_some_and(|d|d!=v))
                || (arg("--mmproj").is_none() && (r.projector_retained.is_some() || r.projector_geometry.is_some()
                    || r.projector_host_bytes.is_some() || a.iter().any(|d|d.projector_bytes.is_some())))
                || (arg("--mmproj").is_some() && (matches!(r.status.as_str(),"screened"|"equivalent"|"execution_oom"|"media_execution_failed")
                    || r.projector_geometry.is_some()) && (r.projector_geometry.is_none() || r.projector_retained.is_none()
                    || r.projector_host_bytes.is_none() || a.iter().any(|d|d.projector_bytes.is_none())
                    || r.projector_host_bytes.zip(r.host_allocation).is_none_or(|(p,h)|p>h)
                    || (r.projector_host_bytes==Some(0) && a.iter().all(|d|d.projector_bytes==Some(0))))) {
                return invalid(i,"invalid retained effective allocation geometry");
            }
            if matches!(r.status.as_str(),"screened"|"equivalent") && arg("--mmproj").is_some()
                && !valid_projector_execution_geometry(r.projector_geometry.as_ref()){
                return invalid(i,"retained projector execution proof missing");
            }
            let mut exceeds=false;
            for (row,budget) in a.iter().zip(&proof.devices){
                let Some(total)=row.lower_bound() else{return invalid(i,"retained allocation overflow");};
                if row.name!=budget.name || crate::sidecar::parse_pci_id(&row.pci)!=crate::sidecar::parse_pci_id(&budget.pci){
                    return invalid(i,"retained allocation device mismatch");
                }
                exceeds|=total>budget.dedicated_free.saturating_add(1048576);
            }
            if exceeds!=(r.status=="allocation_exceeds_dedicated"){return invalid(i,"retained allocation verdict contradicts dedicated budget");}
        }else if r.pipeline.is_some() || r.draft_pipeline.is_some() || r.allocation.is_some() || r.host_allocation.is_some()
            || r.file_backed_lookup_bytes.is_some() || r.file_backed_model_bytes.is_some() || r.effective_batch.is_some() || r.effective_ubatch.is_some() || r.projector_retained.is_some()
            || r.projector_geometry.is_some() || r.projector_host_bytes.is_some(){
            return invalid(i,"unallocated row contains allocation proof");
        }
        if r.status=="equivalent_kv_oom" {
            let witnessed=r.requested_pipeline.is_some() && r.free_before.as_ref().is_some_and(|current|
                current.len()==devices && result.rows[..i].iter().any(|p|p.status=="allocation_oom"
                    && p.kv_allocation_failure==Some(true) && p.context==r.context && p.cache_k==r.cache_k
                    && p.cache_v==r.cache_v && p.unified==r.unified && p.free_before.as_ref().is_some_and(|previous|
                        previous.len()==devices && current.iter().zip(previous).all(|(a,b)|a<=b))));
            if !witnessed || r.init_seconds.is_some() || r.tokens.is_some() || r.free_after.is_some()
                || r.free_allocated.is_some() || r.free_executed.is_some() || r.prefill_seconds.is_some()
                || r.decode_seconds.is_some() || r.free_seconds.is_some() || r.slot_context.is_some(){
                return invalid(i,"equivalent KV failure lacks an identical real constructor failure at no better resources");
            }
            continue;
        }
        if matches!(r.status.as_str(),"host_budget_rejected"|"equivalent"|"deferred_ring"){
            if !(r.init_seconds.is_none() && r.tokens.is_none() && r.free_before.is_none()
                && r.free_after.is_none() && r.free_allocated.is_none() && r.free_executed.is_none()
                && r.prefill_seconds.is_none() && r.decode_seconds.is_none() && r.free_seconds.is_none() && r.slot_context.is_none()){
                return invalid(i,"nonexecuted row contains execution telemetry");
            }
            if r.status=="equivalent" {
                // An alias has no independent allocation or execution. It
                // must refer to a previously validated Auto screen in this
                // same worker with the exact effective geometry and bytes.
                if r.requested_pipeline.is_none() || (arg("--mmproj").is_some() && r.projector_retained!=Some(true))
                    || !result.rows[..i].iter().any(|p|p.status=="screened" && p.requested_pipeline.is_none()
                        && p.context==r.context && p.cache_k==r.cache_k && p.cache_v==r.cache_v && p.unified==r.unified
                        && p.pipeline==r.pipeline && p.draft_pipeline==r.draft_pipeline
                        && p.effective_batch==r.effective_batch && p.effective_ubatch==r.effective_ubatch
                        && p.host_allocation==r.host_allocation && p.file_backed_lookup_bytes==r.file_backed_lookup_bytes
                        && p.file_backed_model_bytes==r.file_backed_model_bytes && p.projector_geometry==r.projector_geometry
                        && p.projector_host_bytes==r.projector_host_bytes
                        && serde_json::to_value(&p.allocation).ok()==serde_json::to_value(&r.allocation).ok()){
                    return invalid(i,"equivalent row lacks exact earlier Auto allocation proof");
                }
            }
            continue;
        }
        if !positive(r.init_seconds) || !memory(&r.free_before) || !memory(&r.free_after){
            return invalid(i,"incomplete retained memory telemetry");
        }
        // ggml_backend_dev_memory is global free memory, not allocations
        // owned by this worker. The native worker releases transient RAII
        // owners and records process commitment before emitting the row.
        // A later global free sample cannot independently disprove execution
        // or the exact PCI-mapped allocation. Keep it as telemetry, not a
        // second cleanup veto. The supervisor has joined the worker and
        // must recheck current dedicated and host resources before admission.
        let valid=match r.status.as_str(){
            "allocation_oom"=>r.tokens.is_none() && r.free_allocated.is_none() && r.free_executed.is_none()
                && r.prefill_seconds.is_none() && r.decode_seconds.is_none() && r.free_seconds.is_none() && r.slot_context.is_none(),
            "allocation_exceeds_dedicated"|"execution_oom"|"media_execution_failed"=>r.slot_context==Some(r.context/slots) && positive(r.free_seconds)
                && memory(&r.free_allocated) && memory(&r.free_executed) && r.tokens.is_none() && r.prefill_seconds.is_none() && r.decode_seconds.is_none(),
            "screened"=>r.slot_context==Some(r.context/slots) && positive(r.prefill_seconds) && positive(r.decode_seconds) && positive(r.free_seconds)
                && memory(&r.free_allocated) && memory(&r.free_executed) && r.tokens.as_ref().is_some_and(|t|t.len()==16 && t.iter().all(|&id|id>=0)),
            _=>false,
        };
        if !valid{return invalid(i,"retained row lacks required execution evidence");}
    }
    let incomplete=result.rows.len()<plan.candidates.len()
        || refine.is_some_and(|a|retained_refinement_midpoint(&result.rows,a,plan).is_some());
    let complete=match result.interrupted.as_deref(){None=>!incomplete,
        Some("fatal_cuda_oom"|"worker_error")=>incomplete || proof.interactive.is_some(),_=>false};
    if !complete{return invalid(result.rows.len(),"retained completion/interruption does not match requested rows");}
    ContextBatchValidation{validated_rows:result.rows.len(),issue:None}
}

fn retained_screen_fits(row:&ContextScreen,free:&[u64],host:Option<u64>)->bool {
    row.allocation.as_ref().is_some_and(|a|a.len()==free.len() && a.iter().zip(free)
        .all(|(r,f)|r.lower_bound().is_some_and(|n|n<=f.saturating_add(1048576))))
        && row.host_allocation.zip(host).is_some_and(|(need,have)|need<=have)
}

// Schema 4 identity discovery embeds this native metadata request.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct IdentityDiscoverySpec {
    cache_k: String,
    cache_v: String,
    unified: bool,
    reserve_bytes: Vec<u64>,
    minimum_slot_context: u32,
}


#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ContextMemoryRow {
    pub name: String,
    pub model: u64,
    // File-backed lookup capacity is not included in resident model bytes.
    #[serde(default,skip_serializing_if="Option::is_none")]
    pub file_backed_lookup_bytes: Option<u64>,
    // Included in model, but not in mandatory physical host allocation.
    #[serde(default,skip_serializing_if="Option::is_none")]
    pub file_backed_model_bytes: Option<u64>,
    pub context: u64,
    pub compute: u64,
}

impl ContextMemoryRow {
    fn resident_model_bytes(&self) -> Option<u64> {
        if self.name != "Host" && self.file_backed_model_bytes.is_some() { return None; }
        self.model.checked_sub(self.file_backed_model_bytes.unwrap_or(0))
    }
    fn resident_total_bytes(&self) -> Option<u64> {
        self.resident_model_bytes()?.checked_add(self.context)?.checked_add(self.compute)
    }
}

#[derive(Debug, Serialize)]
struct PlacementEstimatePlan {
    schema: u32,
    args: Vec<String>,
    placements: PlacementEstimateSpec,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct PlacementEstimateSpec {
    context: u32,
    cache_k: String,
    cache_v: String,
    unified: bool,
    splits: Vec<Vec<u32>>,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PlacementEstimateDevice {
    name: String,
    pci: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct PlacementEstimateRow {
    split: Vec<u32>,
    memory: Vec<ContextMemoryRow>,
    seconds: f64,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PlacementEstimateResult {
    schema: u32,
    architecture: String,
    context: u32,
    cache_k: String,
    cache_v: String,
    unified: bool,
    parallel: u32,
    devices: Vec<PlacementEstimateDevice>,
    rows: Vec<PlacementEstimateRow>,
    seconds: f64,
    weight_loads: u32,
}

fn placement_estimate_plan(launch: &Launch, splits: &[Vec<u32>], devices: &[String]) -> Option<PlacementEstimatePlan> {
    if splits.is_empty() || splits.len()>16 || splits.iter().collect::<HashSet<_>>().len()!=splits.len()
        || splits.iter().any(|s|s.len()!=devices.len() || s.iter().try_fold(0u32,|a,&b|a.checked_add(b)).is_none_or(|n|n==0 || n>i32::MAX as u32)) {
        return None;
    }
    let e=eligible(&launch.args,has_environment_override())?;
    let arg=|flag:&str|e.private_args.windows(2).find(|a|canonical_flag(&a[0])==flag).map(|a|a[1].clone());
    let unified=match (e.private_args.iter().any(|a|a=="--kv-unified"),e.private_args.iter().any(|a|a=="--no-kv-unified")) {
        (true,false)=>true,(false,true)=>false,_=>return None,
    };
    let cache_k=arg("--cache-type-k")?;
    let cache_v=arg("--cache-type-v")?;
    let args=context_worker_args(launch,&splits[0],devices,&[ContextCandidate{context:e.context,
        cache_k:cache_k.clone(),cache_v:cache_v.clone(),unified,host_extra_bytes:0,pipeline:None}])?;
    Some(PlacementEstimatePlan{schema:3,args,placements:PlacementEstimateSpec{
        context:e.context,cache_k,cache_v,unified,splits:splits.to_vec()}})
}

// Validate the complete batch receipt before using any metadata row.
fn validate_placement_estimate(result:&PlacementEstimateResult,plan:&PlacementEstimatePlan,
    device_names:&[String]) -> Option<()> {
    let p=&plan.placements;
    let parallel=plan.args.windows(2).find(|a|a[0]=="--parallel")?.get(1)?.parse::<u32>().ok()?;
    if result.schema!=3 || result.weight_loads!=0 || !native_architecture_matches_gguf(&plan.args,&result.architecture)
        || result.context!=p.context || result.cache_k!=p.cache_k || result.cache_v!=p.cache_v || result.unified!=p.unified
        || result.parallel!=parallel || result.rows.len()!=p.splits.len() || result.devices.len()!=device_names.len()
        || !result.seconds.is_finite() || result.seconds<=0. {
        return None;
    }
    if !result.devices.iter().zip(device_names).all(|(d,name)|&d.name==name && !d.pci.is_empty())
        || result.devices.iter().map(|d|&d.pci).collect::<HashSet<_>>().len()!=device_names.len() { return None; }
    for (row,split) in result.rows.iter().zip(&p.splits) {
        if &row.split!=split || !row.seconds.is_finite() || row.seconds<=0. || row.memory.len()!=device_names.len()+1 {return None;}
        let mut bytes=HashMap::new();
        for r in &row.memory {
            let n=r.resident_total_bytes()?;
            // Also validate the logical total independently of physical admission.
            r.model.checked_add(r.context)?.checked_add(r.compute)?;
            if plan.args.windows(2).any(|a|a[0]=="--load-mode" && a[1]=="none")
                && r.file_backed_model_bytes.is_some_and(|b|b!=0) {return None;}
            if r.file_backed_lookup_bytes.is_some() && r.name!="Host" {return None;}
            if matches!(plan.args.windows(2).find(|a|a[0]=="--lazy-mode").map(|a|a[1].as_str()),Some("ram"|"off")) && r.file_backed_lookup_bytes.is_some_and(|b|b!=0) {return None;}
            if r.name=="Host" && plan.args.windows(2).any(|a|a[0]=="--lazy-mode" && a[1]=="hybrid") && !r.file_backed_lookup_bytes.is_some_and(|b|b>0) {return None;}
            if bytes.insert(r.name.as_str(),n).is_some() {return None;}
        }
        bytes.remove("Host")?;
        for name in device_names {bytes.remove(name.as_str())?;}
        if !bytes.is_empty() {return None;}
    }
    Some(())
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct IdentityDiscoveryMetadata {
    architecture: String,
    native_context: u32,
    weight_loads: u32,
}

#[derive(Debug, Serialize)]
struct IdentityDiscoveryPlan {
    schema:u32,
    args:Vec<String>,
    recommend:IdentityDiscoveryRequest,
}
#[derive(Debug, Serialize)]
#[serde(rename_all="camelCase")]
struct IdentityDiscoveryRequest {
    search:IdentityDiscoverySpec,
    splits:Vec<Vec<u32>>,
    full_layers:u32,
    physical_free:Vec<u64>,
}
#[derive(Debug,Deserialize,Serialize)]
#[serde(deny_unknown_fields)]
struct IdentityDiscoveryRow {
    split:Vec<u32>,
    search:IdentityDiscoveryMetadata,
}
#[derive(Debug,Deserialize,Serialize)]
#[serde(rename_all="camelCase",deny_unknown_fields)]
struct IdentityDiscoveryResult {
    schema:u32,
    devices:Vec<PlacementEstimateDevice>,
    full_layers:u32,
    rows:Vec<IdentityDiscoveryRow>,
    seconds:f64,
    weight_loads:u32,
}
fn seed_layer_split(seed:&crate::model_profiles::PlacementSeed,total:u32,devices:usize)->Option<Vec<u32>> {
    let weights=&seed.tensor_split;
    if weights.is_empty() || weights.len()!=devices || weights.iter().any(|w|!w.is_finite() || *w<0.) { return None; }
    let sum=weights.iter().map(|&w|f64::from(w)).sum::<f64>();
    if !sum.is_finite() || sum<=0. { return None; }
    let mut split=Vec::with_capacity(devices);
    let mut fractions=Vec::with_capacity(devices);
    let mut assigned=0u32;
    for &weight in weights {
        let exact=f64::from(total)*f64::from(weight)/sum;
        if !exact.is_finite() || exact<0. || exact>f64::from(u32::MAX) { return None; }
        let floor=exact.floor() as u32;
        assigned=assigned.checked_add(floor)?;
        split.push(floor);
        fractions.push(exact-f64::from(floor));
    }
    let mut order:Vec<_>=(0..devices).collect();
    order.sort_by(|&a,&b|fractions[b].total_cmp(&fractions[a]).then(a.cmp(&b)));
    for &index in order.iter().take((total-assigned) as usize) { split[index]+=1; }
    Some(split)
}

// One-layer transfers are a local refinement of an observed placement, not
// an eagerly generated Cartesian product of every possible layer assignment.
fn split_neighbors(base:&[u32])->Vec<Vec<u32>> {
    let mut out=vec![];
    for (from,&n) in base.iter().enumerate() {
        if n==0 {continue;}
        for to in 0..base.len() {
            if from==to {continue;}
            let mut split=base.to_vec();split[from]-=1;split[to]+=1;out.push(split);
        }
    }
    out
}

fn proportional_split(total:u32,weights:&[u64])->Option<Vec<u32>> {
    let seed=crate::model_profiles::PlacementSeed{context:0,tensor_split:weights.iter().map(|&n|n as f32).collect(),mmap:false};
    seed_layer_split(&seed,total,weights.len())
}

fn residency_neighbors(base:&[u32])->Vec<Vec<u32>> {
    if base.iter().sum::<u32>()<=1 {return vec![];}
    base.iter().enumerate().filter(|(_,n)|**n>0).map(|(i,_)|{let mut split=base.to_vec();split[i]-=1;split}).collect()
}

fn single_device_identity_plan(launch:&Launch)->Option<IdentityDiscoveryPlan> {
    let base=&[1];
    let devices=&["CUDA0".to_owned()];
    let shape=benchmark_workload(0,&History::default());
    let minimum=shape[0].checked_add(shape[1])?.div_ceil(256).checked_mul(256)?;
    let e=eligible(&launch.args,has_environment_override())?;
    let arg=|flag:&str|e.private_args.windows(2).find(|p|canonical_flag(&p[0])==flag).map(|p|p[1].clone());
    let unified=e.private_args.iter().any(|a|a=="--kv-unified");
    if unified==e.private_args.iter().any(|a|a=="--no-kv-unified"){return None;}
    let parallel:u32=arg("--parallel")?.parse().ok()?;
    let cache_k=arg("--cache-type-k")?;
    let cache_v=arg("--cache-type-v")?;
    let candidate=ContextCandidate{context:minimum.checked_mul(if unified{1}else{parallel})?,
        cache_k:cache_k.clone(),cache_v:cache_v.clone(),unified,host_extra_bytes:0,pipeline:None};
    let args=context_worker_args(launch,base,devices,&[candidate])?;
    Some(IdentityDiscoveryPlan{schema:4,args,recommend:IdentityDiscoveryRequest{
        search:IdentityDiscoverySpec{cache_k,cache_v,unified,reserve_bytes:vec![0;devices.len()],minimum_slot_context:minimum},
        splits:vec![],full_layers:0,physical_free:vec![]}})
}

#[derive(Default, Deserialize, Serialize, Debug)]
struct History {
    schema: u32,
    key: String,
    total: u64,
    requests: VecDeque<[u32; 2]>,
}

fn history(state: &Path, key: &str) -> History {
    let mut h: History =
        read_json(&state.join("history").join(format!("{key}.json"))).unwrap_or_default();
    if h.schema != 1 || h.key != key {
        return History {
            schema: 1,
            key: key.into(),
            ..Default::default()
        };
    }
    h.requests.retain(|r| r[1] > 0);
    while h.requests.len() > HISTORY_WINDOW {
        h.requests.pop_front();
    }
    h.total = h.total.max(h.requests.len() as u64);
    h
}

// Import only a workload history whose exact old fingerprint was observed by
// today's native identity probe. Never infer compatibility from a model name,
// context size, or an opaque hash belonging to an earlier runtime.
fn initialize_history(state: &Path, key: &str, native_key: Option<&str>,
    worker_hash: Option<&str>, recommended: bool) -> History {
    let current=history(state,key);
    if !current.requests.is_empty() {return current;}
    let Some(native_key)=native_key.filter(|k|valid_key(k)) else{return current;};
    let keys=if recommended {
        let Some(worker)=worker_hash.filter(|k|valid_key(k)) else{return current;};
        // The old production MCC entry point always used minimum 1024.
        [3,2,1].map(|v|format!("{:x}",Sha256::digest(format!("recommended-v{v}:{native_key}:{worker}:1024").as_bytes()))).to_vec()
    }else{vec![native_key.to_owned()]};
    let Some(mut previous)=keys.iter().map(|k|history(state,k)).find(|h|!h.requests.is_empty()) else{return current;};
    previous.key=key.to_owned();
    let Some(_lock)=try_lock(&state.join("locks").join(format!("history-{key}.lock"))) else {
        eprintln!("[placement] workload history migration could not acquire the destination lock");
        let current=history(state,key);
        return if current.requests.is_empty(){previous}else{current};
    };
    // A resident observer may have recorded requests since the initial read.
    let current=history(state,key);
    if !current.requests.is_empty(){return current;}
    if let Err(error)=write_json(&state.join("history").join(format!("{key}.json")),&previous) {
        eprintln!("[placement] workload history migration write failed: {error}");
    }
    previous
}

/// Snapshot of Code Dweller's tracked resident inference activity. Absence
/// of active pool slots does not establish globally idle GPU hardware.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all="camelCase")]
pub(crate) struct ContentionSnapshot {
    pub residents: Vec<ResidentWorkload>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all="camelCase")]
pub(crate) struct ResidentWorkload {
    pub server_id: String,
    pub load_generation: u64,
    pub active_slots: usize,
    // None means PCI mapping or allocation evidence is unavailable, not CPU-only.
    pub gpu_devices: Option<Vec<crate::sidecar::PciId>>,
}

fn estimate(_context: u32, history: &History) -> [u32; 2] {
    if history.requests.is_empty() {
        return [1024,1024];
    }
    let n = history.requests.len() as u64;
    [0, 1].map(|i| ((history.requests.iter().map(|r| r[i] as u64).sum::<u64>() + n / 2) / n) as u32)
}

const INTERACTIVE_SHAPE:[u32;2]=[256,64];
pub(crate) const BENCHMARK_PHRASE:&str="The original document contains a list of simple observations about software projects and their automated tests. ";
pub(crate) const BENCHMARK_SUFFIX:&str="\n\nWrite a Python function that merges overlapping intervals. Explain its time complexity and give three test cases.\n";
pub(crate) fn interactive_prompt_tokens(phrase:&Value,suffix:&Value)->Result<Vec<i32>,String>{
    let phrase:Vec<i32>=serde_json::from_value(phrase["tokens"].clone()).map_err(|e|e.to_string())?;
    let suffix:Vec<i32>=serde_json::from_value(suffix["tokens"].clone()).map_err(|e|e.to_string())?;
    if phrase.is_empty() || suffix.len()>INTERACTIVE_SHAPE[0] as usize || phrase.iter().chain(&suffix).any(|n|*n<0){return Err("calibration tokenizer mismatch".into());}
    let mut prompt:Vec<i32>=phrase.iter().copied().cycle().take(INTERACTIVE_SHAPE[0] as usize-suffix.len()).collect();
    prompt.extend(suffix);
    Ok(prompt)
}
pub(crate) fn validated_completion_rates(response:&Value,shape:[u32;2])->Result<(f64,f64),String> {
    let t=&response["timings"];
    if t["prompt_n"].as_u64()!=Some(shape[0] as u64) || t["predicted_n"].as_u64()!=Some(shape[1] as u64) || t["cache_n"].as_u64()!=Some(0) {
        return Err("invalid calibration timing counts".into());
    }
    let tokens:Vec<i32>=serde_json::from_value(response["tokens"].clone()).map_err(|e|e.to_string())?;
    let prefill=t["prompt_per_second"].as_f64().ok_or("missing prefill timing")?;
    let decode=t["predicted_per_second"].as_f64().ok_or("missing decode timing")?;
    if tokens.len()!=shape[1] as usize || tokens.iter().any(|&t|t<0) || !prefill.is_finite() || !decode.is_finite() || prefill<=0. || decode<=0. { return Err("invalid calibration result".into()); }
    Ok((prefill,decode))
}
const SUSTAINED_SHAPE:[u32;2]=[1024,1024];
const FIT_PROMPT:u32=128;

fn benchmark_workload(_context: u32, _history: &History) -> [u32; 2] { INTERACTIVE_SHAPE }

// The server must hold the complete uncached prompt and requested completion
// in one sequence. A short retained screen is allocation evidence only.
fn sustained_context_fits(context:u32,slots:u32,shape:[u32;2])->bool {
    slots>0 && shape[0].checked_add(shape[1]).and_then(|n|n.checked_mul(slots)).is_some_and(|required|context>=required)
}

fn record(state: &Path, key: &str, pair: [u32; 2]) {
    if !valid_key(key) || pair[1] == 0 {
        return;
    }
    let Some(_lock) = try_lock(&state.join("locks").join(format!("history-{key}.lock"))) else {
        return;
    };
    let mut h = history(state, key);
    h.requests.push_back(pair);
    h.total = h.total.saturating_add(1);
    while h.requests.len() > HISTORY_WINDOW {
        h.requests.pop_front();
    }
    if let Err(e) = write_json(&state.join("history").join(format!("{key}.json")), &h) {
        eprintln!("[placement] history write failed: {e}");
    }
}

// Conditions describe observations, not an admission restriction. In particular,
// zero sampled GPU utilization and zero tracked requests do not prove global idleness.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all="camelCase")]
struct BenchmarkEnvironment {
    pool: ContentionSnapshot,
    gpu_utilization: Option<Vec<u32>>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all="camelCase")]
struct BenchmarkConditions {
    shape: [u32;2],
    before: BenchmarkEnvironment,
    observed_pool: Vec<ContentionSnapshot>,
    after: Option<BenchmarkEnvironment>,
}
impl BenchmarkEnvironment {
    fn gpu_activity(&self)->Option<Vec<bool>> {self.gpu_utilization.as_ref().map(|v|v.iter().map(|&n|n>0).collect())}
}
impl BenchmarkConditions {
    fn observe(&mut self,pool:ContentionSnapshot) {
        if !self.observed_pool.contains(&pool){self.observed_pool.push(pool);}
    }
    fn stable_pool(&self,pool:&ContentionSnapshot)->bool {
        self.before.pool==*pool && self.observed_pool.iter().all(|s|s==pool)
            && self.after.as_ref().is_none_or(|a|a.pool==*pool)
    }
    fn quality(&self,current:&BenchmarkEnvironment)->u8 {
        // Compare known active workloads; absence of telemetry stays unknown.
        let active=|pool:&ContentionSnapshot|pool.residents.iter().filter(|r|r.active_slots>0).cloned().collect::<Vec<_>>();
        let now=active(&current.pool);
        if active(&self.before.pool)!=now || self.observed_pool.iter().any(|s|active(s)!=now)
            || self.after.as_ref().is_none_or(|a|active(&a.pool)!=now){return 3;}
        match (self.before.gpu_activity(),self.after.as_ref().and_then(BenchmarkEnvironment::gpu_activity),current.gpu_activity()) {
            (Some(a),Some(b),Some(c)) if a==c && b==c=>0,
            (Some(_),Some(_),Some(_))=>3,
            _=>1,
        }
    }
    fn key(&self)->String {
        // Keep distinct observed workload classes without creating a new cache
        // row for every percentage fluctuation of the same background activity.
        let active=|pool:&ContentionSnapshot|pool.residents.iter().filter(|r|r.active_slots>0).cloned().collect::<Vec<_>>();
        let mut observed=Vec::new();
        for snapshot in &self.observed_pool {let a=active(snapshot);if !observed.contains(&a){observed.push(a);}}
        json!([self.shape,active(&self.before.pool),observed,self.after.as_ref().map(|a|active(&a.pool)),self.before.gpu_activity(),self.after.as_ref().and_then(BenchmarkEnvironment::gpu_activity)]).to_string()
    }

    fn comparable_variance(&self,other:&Self)->bool {
        self.shape==other.shape && self.key()==other.key()
            && self.after.is_some() && other.after.is_some()
            && self.before.gpu_utilization.is_some() && other.before.gpu_utilization.is_some()
            && self.after.as_ref().is_some_and(|a|a.gpu_utilization.is_some())
            && other.after.as_ref().is_some_and(|a|a.gpu_utilization.is_some())
            && self.stable_pool(&self.before.pool) && other.stable_pool(&other.before.pool)
            && self.before.gpu_activity()==self.after.as_ref().and_then(BenchmarkEnvironment::gpu_activity)
            && other.before.gpu_activity()==other.after.as_ref().and_then(BenchmarkEnvironment::gpu_activity)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all="camelCase")]
struct BenchmarkSample {
    id: String,
    prefill_tps: f64,
    decode_tps: f64,
    conditions: BenchmarkConditions,
}
impl BenchmarkSample {
    fn valid(&self)->bool {
        !self.id.is_empty() && matches!(self.conditions.shape,INTERACTIVE_SHAPE|SUSTAINED_SHAPE) && self.conditions.after.is_some()
            && self.prefill_tps.is_finite() && self.prefill_tps>0.
            && self.decode_tps.is_finite() && self.decode_tps>0.
    }
    fn seconds(&self,workload:[u32;2])->f64 {
        paired_seconds(self.prefill_tps,self.decode_tps,workload)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Rate {
    #[serde(default)]
    context: u32,
    split: Vec<u32>,
    prefill_tps: f64,
    decode_tps: f64,
    samples: u32,
    #[serde(default,skip_serializing_if="Vec::is_empty")]
    sample_pairs: Vec<BenchmarkSample>,
    #[serde(default)]
    qualified: bool,
    #[serde(default,skip_serializing_if="Option::is_none")]
    conditions: Option<BenchmarkConditions>,
    memory: Vec<ObservedVram>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pipeline_parallelism: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    host_model_mib: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    file_backed_model_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    gpu_model_mib: Vec<f64>,
    // Absent on old rows: retain historical evidence, never reuse it as a
    // verified allocation. Native CUDA ordinal order is bound to PCI.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    allocation_pci: Vec<crate::sidecar::PciId>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    allocated_gpu_mib_lower_bound: Vec<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    load_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    host_required_bytes: Option<u64>,
}

impl Rate {
    fn valid_samples(&self)->bool {
        if self.sample_pairs.is_empty(){return self.samples>0;}
        let Some(conditions)=self.conditions.as_ref() else{return false;};
        let key=conditions.key();
        let mut ids=HashSet::new();
        self.samples as usize==self.sample_pairs.len() && self.sample_pairs.iter().all(|s|s.valid() && ids.insert(&s.id) && s.conditions.key()==key)
            && self.sample_pairs.iter().any(|s|s.prefill_tps==self.prefill_tps && s.decode_tps==self.decode_tps)
    }
    fn is_qualified(&self)->bool {
        self.selection_eligible() && self.qualified
    }
    fn selection_eligible(&self)->bool {
        !self.sample_pairs.is_empty() && self.valid_samples()
            && self.conditions.as_ref().is_some_and(|c|c.shape==INTERACTIVE_SHAPE)
    }
    fn has_allocation_proof(&self, devices: &[crate::sidecar::PciId]) -> bool {
        let n = devices.len();
        n > 0 && self.allocation_pci.as_slice() == devices && self.split.len() == n
            && devices.iter().collect::<HashSet<_>>().len() == n
            && self.allocated_gpu_mib_lower_bound.len() == n
            && self.memory.len() == n && self.gpu_model_mib.len() == n
            && self.allocated_gpu_mib_lower_bound.iter().enumerate().all(|(i, &mib)| {
                (self.split[i] == 0 && self.gpu_model_mib[i] == 0.0 || mib > 0.0)
                    && crate::sidecar::dedicated_allocation_fits(mib, self.memory[i].start_free_bytes)
            })
    }
}

fn measurement_key(r:&Rate)->(u32,Vec<u32>,Option<String>,Option<bool>,Option<String>,bool) {
    (r.context,r.split.clone(),r.load_mode.clone(),r.pipeline_parallelism,r.conditions.as_ref().map(BenchmarkConditions::key),r.sample_pairs.is_empty())
}
fn merge_measurement_for_workload(rows:&mut Vec<Rate>,mut rate:Rate,workload:[u32;2]) {
    let key=measurement_key(&rate);
    if let Some(old)=rows.iter_mut().find(|r|measurement_key(r)==key){
        if !old.sample_pairs.is_empty() && !rate.sample_pairs.is_empty() {
            let mut pairs=old.sample_pairs.clone();
            let had_new=rate.sample_pairs.iter().any(|s|!pairs.iter().any(|p|p.id==s.id));
            for sample in rate.sample_pairs {if !pairs.iter().any(|p|p.id==sample.id){pairs.push(sample);}}
            let mut ranked=pairs.iter().collect::<Vec<_>>();
            ranked.sort_by(|a,b|a.seconds(workload).total_cmp(&b.seconds(workload)));
            let median=ranked[ranked.len()/2];
            rate.prefill_tps=median.prefill_tps;rate.decode_tps=median.decode_tps;
            rate.samples=pairs.len() as u32;
            rate.qualified=rate.qualified || (!had_new && old.qualified);
            rate.sample_pairs=pairs;
        }
        *old=rate;
    }else{rows.push(rate);}
}
fn paired_seconds(prefill:f64,decode:f64,workload:[u32;2])->f64 {
    f64::from(workload[0])/prefill+f64::from(workload[1])/decode
}
// Pick a real pair, not independently selected prefill/decode medians.
fn median_rates(samples:&[(f64,f64)],workload:[u32;2])->Result<(f64,f64),String>{
    if samples.is_empty() || samples.iter().any(|(p,d)|!p.is_finite()||!d.is_finite()||*p<=0.||*d<=0.){
        return Err("missing or invalid calibration samples".into());
    }
    let mut sorted=samples.to_vec();
    sorted.sort_by(|a,b|paired_seconds(a.0,a.1,workload).total_cmp(&paired_seconds(b.0,b.1,workload)));
    Ok(sorted[sorted.len()/2])
}
fn workload_seconds(rate:&Rate,workload:[u32;2])->f64 {
    let pairs=rate.sample_pairs.iter().map(|s|(s.prefill_tps,s.decode_tps)).collect::<Vec<_>>();
    let (p,d)=median_rates(&pairs,workload).unwrap_or((rate.prefill_tps,rate.decode_tps));
    paired_seconds(p,d,workload)
}

// A repeat decision uses measured relative dispersion within a comparable
// workload/condition class, not the spread between different placements.
// A single observation cannot establish its own variance.
fn finalist_needs_repeat(leader:&Rate,challenger:&Rate,rows:&[Rate],workload:[u32;2],current:&BenchmarkEnvironment)->bool {
    if !leader.selection_eligible() || !challenger.selection_eligible(){return false;}
    if leader.context!=challenger.context && near_equivalent_workload(leader,challenger,workload){return false;}
    let Some(a)=leader.conditions.as_ref() else{return false;};
    let Some(b)=challenger.conditions.as_ref() else{return false;};
    if !a.comparable_variance(b) || a.quality(current)!=0 || b.quality(current)!=0 {return false;}
    let comparable_times=|r:&Rate|r.sample_pairs.iter().filter(|s|s.valid() && s.conditions.comparable_variance(a))
        .map(|s|s.seconds(workload)).collect::<Vec<_>>();
    let relative_stddev=|times:&[f64]|->Option<f64> {
        if times.len()<2 {return None;}
        let mean=times.iter().sum::<f64>()/times.len() as f64;
        let variance=times.iter().map(|t|(t-mean).powi(2)).sum::<f64>()/(times.len()-1) as f64;
        (mean.is_finite() && mean>0. && variance.is_finite()).then_some(variance.sqrt()/mean)
    };
    let leading=comparable_times(leader);
    let trailing=comparable_times(challenger);
    let historical=rows.iter().filter_map(|r|relative_stddev(&comparable_times(r))).fold(None::<f64>,|best,sigma|Some(best.map_or(sigma,|old|old.max(sigma))));
    let lead_sigma=relative_stddev(&leading).or(historical);
    let trail_sigma=relative_stddev(&trailing).or(historical);
    // With no variance evidence, request another comparable observation of
    // the leaders rather than treating a single point as noiseless.
    let (Some(sa),Some(sb))=(lead_sigma,trail_sigma) else{
        let ta=workload_seconds(leader,workload);let tb=workload_seconds(challenger,workload);
        let tolerance=(ta+tb)/f64::from(a.shape[0].min(a.shape[1]).max(1));
        return (ta-tb).abs()<=tolerance && (leading.len()<2 || trailing.len()<2);
    };
    let ta=workload_seconds(leader,workload);
    let tb=workload_seconds(challenger,workload);
    // The standard-error envelope is an empirical uncertainty heuristic,
    // not a guaranteed statistical bound. It narrows with more observations.
    let ea=ta*sa/(leading.len().max(1) as f64).sqrt();
    let eb=tb*sb/(trailing.len().max(1) as f64).sqrt();
    ta!=tb && ea+eb>0. && (tb-ta).abs()<=ea+eb
}

fn set_value_arg(args: &mut Vec<String>, flag: &str, value: &str) {
    if let Some(i) = args.iter().position(|a| canonical_flag(a) == flag) {
        args[i+1] = value.to_owned();
    } else {
        args.extend([flag.to_owned(), value.to_owned()]);
    }
}

fn adaptive_cache_key(launch: &Launch, devices: &[(u32,u32,u32,u32)], recommended: bool) -> Option<String> {
    let e = eligible(&launch.args, has_environment_override())?;
    let mut args = e.private_args;
    if recommended { set_value_arg(&mut args, "--ctx-size", "0"); }
    set_value_arg(&mut args, "--fit-target", "0");
    let mut files = vec![];
    for flag in ["--model", "--mmproj", "--spec-draft-model"] {
        if let Some(pair) = args.windows(2).find(|p| canonical_flag(&p[0]) == flag) {
            let path = fs::canonicalize(&pair[1]).ok()?;
            let meta = fs::metadata(&path).ok()?;
            files.push(json!([flag, path, meta.len(), meta.modified().ok()?.duration_since(UNIX_EPOCH).ok()?.as_nanos().to_string()]));
        }
    }
    let markers = ["placement-management.json","context-calibration.json"].map(|name| hash_file(&launch.cwd.join(name)));
    let identity = json!({"schema":4,"comparisonShape":INTERACTIVE_SHAPE,"recommended":recommended,"args":args,"files":files,
        "devices":devices,"cudaVisibleDevices":launch.cuda_visible_devices,"runtimeMarkers":markers});
    Some(format!("{:x}",Sha256::digest(serde_json::to_vec(&identity).ok()?)))
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, Hash)]
#[serde(rename_all="camelCase")]
pub(crate) struct AdaptiveCandidate {
    context: u32,
    split: Vec<u32>,
    mmap: String,
    pipeline: Option<bool>,
}

fn recommended_context_floor(slots:u32, requested:u32)->Option<u32> {
    let alignment=slots.checked_mul(256).filter(|n|*n>0)?;
    let shape=INTERACTIVE_SHAPE;
    let workload=shape[0].checked_add(shape[1])?.checked_mul(slots)?;
    requested.max(workload).div_ceil(alignment).checked_mul(alignment)
}

fn adaptive_contexts(custom: u32, recommended: bool, native: u32, slots: u32, seeds: &[crate::model_profiles::PlacementSeed], requested_minimum:u32) -> Vec<u32> {
    if !recommended { return vec![custom]; }
    let Some(alignment)=256u32.checked_mul(slots).filter(|&n|n>0) else{return vec![];};
    let maximum = native.saturating_mul(slots).min(i32::MAX as u32) / alignment * alignment;
    // Metadata references must be representable by both the native protocol
    // and the requested number of KV slots. Never invent a misaligned floor.
    let Some(minimum)=recommended_context_floor(slots,requested_minimum) else{return vec![];};
    if minimum>maximum {return vec![];}
    let mut contexts = vec![maximum];
    for seed in seeds {
        if seed.context <= maximum && seed.context % alignment == 0 && !contexts.contains(&seed.context) {
            contexts.push(seed.context);
        }
    }
    if !contexts.contains(&minimum) { contexts.push(minimum); }
    contexts.retain(|&n| n >= minimum);
    contexts
}

fn direct_ram_policy(policy:&str)->bool {policy.starts_with("direct:")}
fn base_ram_policy(policy:&str)->&str {policy.strip_prefix("direct:").unwrap_or(policy)}

// Only repeated, comparable complete samples can justify a context preference
// over a small measured time advantage. This is an empirical uncertainty
// envelope, not a formal statistical-equivalence claim or a fixed speed tax.
fn near_equivalent_workload(a:&Rate,b:&Rate,workload:[u32;2])->bool {
    let (Some(ac),Some(bc))=(a.conditions.as_ref(),b.conditions.as_ref()) else{return false;};
    if !ac.comparable_variance(bc){return false;}
    let interval=|r:&Rate|->Option<(f64,f64)> {
        let times=r.sample_pairs.iter().filter(|s|s.valid() && s.conditions.comparable_variance(ac))
            .map(|s|s.seconds(workload)).collect::<Vec<_>>();
        if times.len()<2{return None;}
        let n=times.len() as f64;
        let mean=times.iter().sum::<f64>()/n;
        let se=(times.iter().map(|t|(t-mean).powi(2)).sum::<f64>()/(n-1.)/n).sqrt();
        let lo=times.iter().copied().fold(f64::INFINITY,f64::min)-se;
        let hi=times.iter().copied().fold(f64::NEG_INFINITY,f64::max)+se;
        (lo.is_finite() && hi.is_finite()).then_some((lo,hi))
    };
    match (interval(a),interval(b)) {
        (Some((al,ah)),Some((bl,bh)))=>al<=bh && bl<=ah,
        _=>false,
    }
}

fn adaptive_winner<'a>(rows: &'a [Rate], devices: &[crate::sidecar::PciId], full: u32, contexts: &[u32], free: &[u64],
    host: Option<u64>, workload: [u32;2], policy: &str, explicit_pipeline: Option<bool>, rejected:&[AdaptiveCandidate]) -> Option<&'a Rate> {
    let direct=direct_ram_policy(policy);
    let policy=base_ram_policy(policy);
    let feasible=rows.iter().filter(|r| {
        let layers = r.split.iter().sum::<u32>();
        r.context>=INTERACTIVE_SHAPE.iter().sum::<u32>()
            && !rejected.iter().any(|c|c.context==r.context && c.split==r.split
            && r.load_mode.as_deref()==Some(c.mmap.as_str()) && c.pipeline==r.pipeline_parallelism)
            && r.selection_eligible()
            && contexts.contains(&r.context)
            && (if direct {layers>0 && layers<full} else {layers==full || (layers>0 && layers<full && policy!="off")})
            && explicit_pipeline.is_none_or(|p| r.pipeline_parallelism == Some(p))
            && r.memory.len() == free.len()
            // Actual native model + context + compute allocation proof,
            // including draft contexts, is required in native PCI order.
            && r.has_allocation_proof(devices)
            && r.allocated_gpu_mib_lower_bound.iter().zip(free)
                .all(|(&mib, &f)| crate::sidecar::dedicated_allocation_fits(mib, f))
            // Historical system-wide VRAM pressure is diagnostic evidence,
            // not a per-model allocation requirement. A matching native
            // allocation bound permits an attempt, not a guarantee of fit;
            // actual final-server allocation and inference must still pass.
            && r.host_required_bytes.is_none_or(|n|host.is_some_and(|h|h>=n))
    }).collect::<Vec<_>>();
    // Light retains the existing least-offload policy among partial placements.
    // Direct entry admits only partial placements; recovery still prefers full GPU.
    let partial_depth=feasible.iter().map(|r|r.split.iter().sum::<u32>()).filter(|&n|n<full).max();
    let priority=|r:&Rate| {
        let n=r.split.iter().sum::<u32>();
        (!direct && n!=full, policy=="light" && n<full && Some(n)!=partial_depth)
    };
    let cmp_time=|a:&Rate,b:&Rate|workload_seconds(a,workload).total_cmp(&workload_seconds(b,workload));
    let fastest=feasible.iter().copied().min_by(|a,b|priority(a).cmp(&priority(b)).then_with(||cmp_time(a,b)))?;
    // Anchor equivalence to the fastest verified row, not a transitive chain
    // of increasingly slower rows. First remove dominated choices: a wider
    // noise envelope must never let a smaller AND slower placement beat a
    // larger, faster feasible one within the same authorized priority class.
    feasible.iter().copied().filter(|r|priority(r)==priority(fastest) &&
        !feasible.iter().any(|other|priority(other)==priority(r) &&
            other.context>=r.context && !cmp_time(other,r).is_gt() &&
            (other.context>r.context || cmp_time(other,r).is_lt())) &&
        (cmp_time(r,fastest).is_eq() || near_equivalent_workload(r,fastest,workload)))
        .min_by(|a,b|b.context.cmp(&a.context)
            .then_with(||cmp_time(a,b))
            .then_with(||b.split.iter().sum::<u32>().cmp(&a.split.iter().sum::<u32>()))
            .then_with(||a.split.cmp(&b.split))
            .then_with(||a.load_mode.cmp(&b.load_mode)).then_with(||a.pipeline_parallelism.cmp(&b.pipeline_parallelism)))
}

/// Physical dedicated-memory observations in the native fitter's PCI order.
/// Sampled after readiness and during/after the inference benchmark.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
struct ObservedVram {
    start_free_bytes: u64,
    min_free_bytes: u64,
    reserve_bytes: u64,
}

impl ObservedVram {
    fn valid(&self, layers: u32) -> bool {
        self.start_free_bytes >= self.min_free_bytes
            && (layers == 0 || self.start_free_bytes > self.min_free_bytes)
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Profile {
    schema: u32,
    key: String,
    #[serde(default)]
    full_layers: u32,
    #[serde(default)]
    searched_free: Vec<u64>,
    #[serde(default)]
    searched_policy: Option<String>,
    #[serde(default)]
    searched_min_context: u32,
    prompt_tokens: u32,
    generated_tokens: u32,
    rows: Vec<Rate>,
    #[serde(default)]
    expanded: bool,
    #[serde(default)]
    observed_at: u64,
    #[serde(default)]
    calibration_seconds: Option<f64>,
}

fn profile(state: &Path, key: &str) -> Option<Profile> {
    let p: Profile = read_json(&state.join("profiles").join(format!("{key}.json")))?;
    validate_profile(p,key)
}

fn validate_profile(p:Profile,key:&str)->Option<Profile> {
    if p.schema != 3
        || p.key != key
        || p.full_layers == 0
        || p.prompt_tokens == 0
        || p.generated_tokens < 2
        || p.rows.is_empty()
    {
        return None;
    }
    let n = p.rows[0].split.len();
    let total = u64::from(p.full_layers);
    let mut seen = HashSet::new();
    if n == 0
        || total == 0
        || !p.rows.iter().all(|r| {
            r.split.len() == n
                && r.context >= 256
                && r.split.iter().map(|&x| x as u64).sum::<u64>() <= total
                && r.split.iter().map(|&x| x as u64).sum::<u64>() > 0
                && seen.insert(measurement_key(r))
                && r.valid_samples()
                && r.pipeline_parallelism.is_some()
                && r.host_model_mib.is_some_and(|m|m.is_finite() && m>=0.)
                && r.file_backed_model_bytes.is_none_or(|b| {
                    (b==0 || r.load_mode.as_deref()==Some("mmap")) &&
                    r.host_model_mib.is_some_and(|m| b as f64/1048576. <= m)
                })
                && r.gpu_model_mib.len()==n && r.gpu_model_mib.iter().all(|m|m.is_finite() && *m>=0.)
                && ((r.allocation_pci.is_empty() && r.allocated_gpu_mib_lower_bound.is_empty())
                    || r.has_allocation_proof(&r.allocation_pci))
                && match (&r.load_mode,r.host_required_bytes) {
                    (None,None) => true,
                    (Some(mode),Some(bytes)) => matches!(mode.as_str(),"none"|"mmap") && bytes>0,
                    _ => false,
                }
                && r.memory.len() == n
                && r.memory.iter().zip(&r.split).all(|(m, &layers)| m.valid(layers))
                && r.prefill_tps.is_finite()
                && r.prefill_tps > 0.
                && r.decode_tps.is_finite()
                && r.decode_tps > 0.
        })
    {
        return None;
    }
    Some(p)
}

// Earlier attempts have complete verified trial receipts even if a later
// candidate was cancelled. Recover only identical runtime/configuration keys
// and full-workload rows; never turn a partial trial into a measurement.
#[cfg(windows)]
fn recover_interrupted_profile(report:&AttemptHandle,key:&str,full:u32,workload:[u32;2])->Option<Profile> {
    use std::io::BufRead;
    let mut attempts=fs::read_dir(report.state.join("attempt-history")).ok()?
        .filter_map(Result::ok).filter_map(|entry| {
            let a:Attempt=read_json(&entry.path().join("attempt.json"))?;
            (a.model_id==report.model_id && a.id!=report.id && a.key.as_deref()==Some(key)
                && !a.ready).then_some((a,entry.path()))
        }).collect::<Vec<_>>();
    attempts.sort_by_key(|(a,_)|std::cmp::Reverse(a.updated_at));
    for (a,dir) in attempts {
        let Ok(file)=File::open(dir.join("trials.jsonl")) else {continue;};
        let mut rows=Vec::<Rate>::new();
        for line in std::io::BufReader::new(file).lines().map_while(Result::ok) {
            let Ok(value)=serde_json::from_str::<Value>(&line) else {continue;};
            let t=&value["trial"];
            if t["status"]!="verified" || t["shape"]!=json!(INTERACTIVE_SHAPE)
                || !t["promptHash"].as_str().is_some_and(valid_key) {continue;}
            let Ok(row)=serde_json::from_value::<Rate>(t["rate"].clone()) else {continue;};
            if !row.selection_eligible() || t["candidate"]["context"]!=json!(row.context)
                || t["candidate"]["split"]!=json!(row.split)
                || t["candidate"]["mmap"]!=json!(row.load_mode) {continue;}
            merge_measurement_for_workload(&mut rows,row,workload);
        }
        let count=rows.len();
        let p=Profile{searched_min_context:0,schema:3,key:key.to_owned(),full_layers:full,searched_free:a.physical_free,searched_policy:None,
            prompt_tokens:workload[0],generated_tokens:workload[1],rows,expanded:false,observed_at:0,calibration_seconds:None};
        if let Some(p)=validate_profile(p,key) {
            report.record_trial(&json!({"status":"interrupted_measurements_recovered","sourceAttempt":a.id,"rows":count})).ok()?;
            return Some(p);
        }
    }
    None
}

#[cfg(windows)]
fn earlier_incomplete_benchmarks(report:&AttemptHandle,key:&str)->Vec<AdaptiveCandidate> {
    use std::io::BufRead;
    let mut candidates=Vec::new();
    let Ok(entries)=fs::read_dir(report.state.join("attempt-history")) else {return candidates;};
    for entry in entries.filter_map(Result::ok) {
        let Some(a):Option<Attempt>=read_json(&entry.path().join("attempt.json")) else{continue;};
        if a.model_id!=report.model_id || a.id==report.id || a.key.as_deref()!=Some(key){continue;}
        let Ok(file)=File::open(entry.path().join("trials.jsonl")) else{continue;};
        for line in std::io::BufReader::new(file).lines().map_while(Result::ok){
            let Ok(v)=serde_json::from_str::<Value>(&line) else{continue;};
            let t=&v["trial"];
            if t["status"]!="performance_dominated"{continue;}
            if let Ok(c)=serde_json::from_value::<AdaptiveCandidate>(t["candidate"].clone()){
                if !candidates.contains(&c){candidates.push(c);}
            }
        }
    }
    candidates
}

// The frontend selects an exact library model ID, not a display name or an
// arbitrary filesystem/cache key. A report describes the last adaptive attempt;
// only the native identity probe can validate it against today's configuration.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Attempt {
    model_id: String,
    id: String,
    status: String,
    key: Option<String>,
    context: Option<u32>,
    workload: Option<[u32; 2]>,
    baseline: Option<Vec<u32>>,
    selected: Option<Vec<u32>>,
    #[serde(default)]
    selected_load_mode: Option<String>,
    #[serde(default)]
    selected_pipeline: Option<bool>,
    selection_source: Option<String>,
    fit_seconds: Option<f64>,
    ready: bool,
    updated_at: u64,
    #[serde(default)]
    detail: Option<String>,
    #[serde(default)]
    budget: Vec<FitBudget>,
    #[serde(default)]
    physical_free: Vec<u64>,
    #[serde(default)]
    full_scan_failed: bool,
    #[serde(default)]
    reference: Option<Vec<u32>>,
    #[serde(default)]
    pid: Option<u32>,
    #[serde(default)]
    trials: Vec<Trial>,
    #[serde(default)]
    phases: Vec<PhaseTiming>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct PhaseTiming {
    name: String,
    seconds: f64,
    success: bool,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct TrialTiming {
    total_seconds: f64,
    phases: Vec<PhaseTiming>,
}

// Each phase is measured once with a monotonic clock, including failed loads.
// A failed startup is not a zero-second inference benchmark.
struct TrialClock {
    started: Instant,
    active: Option<(&'static str, Instant)>,
    phases: Vec<PhaseTiming>,
}

impl TrialClock {
    fn new() -> Self {
        let started = Instant::now();
        Self { started, active: Some(("preflight", started)), phases: vec![] }
    }

    fn end(&mut self, success: bool) {
        if let Some((name, start)) = self.active.take() {
            self.phases.push(PhaseTiming { name: name.into(), seconds: start.elapsed().as_secs_f64(), success });
        }
    }

    fn next(&mut self, name: &'static str) {
        self.end(true);
        self.active = Some((name, Instant::now()));
    }

    fn finish(mut self, success: bool) -> TrialTiming {
        self.end(success);
        TrialTiming { total_seconds: self.started.elapsed().as_secs_f64(), phases: self.phases }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct Trial {
    split: Vec<u32>,
    result: String,
    detail: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    timing: Option<TrialTiming>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    reused_from_attempt: Option<String>,
}

impl Trial {
    fn measured(split: &[u32], result: &str, detail: Option<String>, timing: TrialTiming) -> Self {
        Self { split: split.to_vec(), result: result.into(), detail, timing: Some(timing), reused_from_attempt: None }
    }
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct FitBudget {
    split: Vec<u32>,
    device: u32,
    used_bytes: u64,
    available_bytes: u64,
    reserve_bytes: u64,
}

// Recovery uses per-candidate resource evidence, not the last estimate.
// Exact assigned weights can prove an impossible full-GPU allocation even
// when launching a process would only cause an avoidable allocation failure.
#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct NearMiss {
    split: Vec<u32>,
    deficit_bytes: u64,
    available_bytes: u64,
    weight_bound: bool,
    actual_allocation_bound: bool,
    devices: Vec<NearMissDevice>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct NearMissDevice {
    device: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pci: Option<crate::sidecar::PciId>,
    required_bytes: u64,
    available_bytes: u64,
    deficit_bytes: u64,
}

fn closest_memory_rejection(a: &Attempt, journal: &Path) -> Option<NearMiss> {
    use std::io::BufRead;
    let baseline = a.baseline.as_ref()?;
    let nd = baseline.len();
    let full = baseline.iter().map(|&n| u64::from(n)).sum::<u64>();
    let file = std::fs::File::open(journal).ok()?;
    std::io::BufReader::new(file).lines().filter_map(Result::ok).filter_map(|line| {
        let entry: Value = serde_json::from_str(&line).ok()?;
        let t = &entry["trial"];
        let candidate: AdaptiveCandidate = serde_json::from_value(t["candidate"].clone()).ok()?;
        if candidate.split.len() != nd || candidate.split.iter().map(|&n| u64::from(n)).sum::<u64>() != full {
            return None;
        }
        let free: Vec<u64> = serde_json::from_value(t["physicalFree"].clone()).ok()?;
        if free.len() != nd { return None; }
        let status = t["status"].as_str()?;
        let weight_bound = matches!(status, "known_weight_bound" | "weight_bytes_exceed_physical_free");
        let required: Vec<u64> = match status {
            "actual_gpu_allocation_exceeds_physical_free" =>
                serde_json::from_value(t["requiredGpuBytesLowerBound"].clone()).ok()?,
            "known_weight_bound" =>
                serde_json::from_value(t["requiredModelBytes"].clone()).ok()?,
            "weight_bytes_exceed_physical_free" => {
                let rows = t["estimated"].as_array()?;
                (0..nd).map(|i| {
                    let name = format!("CUDA{i}");
                    rows.iter().find(|r| r["name"].as_str() == Some(name.as_str()))?["model"].as_u64()
                }).collect::<Option<Vec<_>>>()?
            }
            // A CUDA error without reported actual allocation bytes is not
            // quantitative evidence of a deficit. Never substitute estimates.
            _ => return None,
        };
        if required.len() != nd { return None; }
        let pci_devices: Option<Vec<crate::sidecar::PciId>> = serde_json::from_value(t["pciDevices"].clone()).ok()
            .filter(|ids: &Vec<_>| ids.len() == nd);
        let devices: Vec<_> = required.iter().zip(&free).enumerate().map(|(device,(need,have))| {
            let upper = if weight_bound { *have } else { have.saturating_add(1048576) };
            NearMissDevice { device, pci: pci_devices.as_ref().map(|ids| ids[device]),
                required_bytes: *need, available_bytes: *have, deficit_bytes: need.saturating_sub(upper) }
        }).collect();
        let deficit = devices.iter().fold(0u64, |sum,d| sum.saturating_add(d.deficit_bytes));
        if deficit == 0 { return None; }
        Some(NearMiss { split: candidate.split, deficit_bytes: deficit,
            available_bytes: free.iter().fold(0u64, |sum,n| sum.saturating_add(*n)), weight_bound,
            actual_allocation_bound: status == "actual_gpu_allocation_exceeds_physical_free", devices })
    }).min_by(|a,b| (a.deficit_bytes, &a.split).cmp(&(b.deficit_bytes,&b.split)))
}

pub(crate) struct AttemptHandle {
    state: PathBuf,
    model_id: String,
    id: String,
    #[cfg(windows)]
    recovery_evidence: std::sync::Mutex<Option<native::RecoveryEvidence>>,
}

fn model_key(model_id: &str) -> String {
    format!("{:x}", Sha256::digest(model_id.as_bytes()))
}

fn model_state_path(state: &Path, folder: &str, model_id: &str) -> PathBuf {
    state.join(folder).join(format!("{}.json", model_key(model_id)))
}

fn attempt(state: &Path, model_id: &str) -> Option<Attempt> {
    let a: Attempt = read_json(&model_state_path(state, "attempts", model_id))?;
    (a.model_id == model_id && a.key.as_ref().is_none_or(|k| valid_key(k))).then_some(a)
}

impl AttemptHandle {
    #[cfg(test)]
    pub(crate) fn start(state: &Path, model_id: &str) -> Self {
        Self::try_start(state, model_id).unwrap()
    }

    pub(crate) fn try_start(state: &Path, model_id: &str) -> io::Result<Self> {
        let _guard = ATTEMPT_GATE.lock().unwrap_or_else(|e| e.into_inner());
        let mut previous = attempt(state, model_id);
        if let Some(old) = &mut previous {
            if let Ok(id) = uuid::Uuid::parse_str(&old.id) {
                let path = state.join("attempt-history").join(id.to_string()).join("attempt.json");
                if !old.ready && matches!(old.status.as_str(),
                    "checking" | "discovering" | "calibrating" | "calibrating_ram" |
                    "validating_allocation" | "loading" | "calibrated" | "cache_reused") {
                    old.detail = Some(format!("A new load started before the previous {} phase completed.", old.status));
                    old.status = "interrupted".into();
                }
                write_json(&path, old)?;
            }
        }
        let handle = Self { state: state.into(), model_id: model_id.into(), id: uuid::Uuid::new_v4().to_string(),
            #[cfg(windows)]
            recovery_evidence: std::sync::Mutex::new(None),
        };
        let started = Attempt {
            model_id: model_id.into(), id: handle.id.clone(), status: "checking".into(),
            key: None, context: None, workload: None, baseline: None, selected: None, selected_load_mode: None, selected_pipeline: None,
            selection_source: None, fit_seconds: None, ready: false, updated_at: now_secs(),
            detail: None, budget: vec![], physical_free: vec![], full_scan_failed: false, reference: None, pid: None, trials: vec![], phases: vec![],
        };
        write_json(&handle.archive_dir().join("attempt.json"), &started)?;
        write_json(&model_state_path(state, "attempts", model_id), &started)?;
        Ok(handle)
    }

    fn archive_dir(&self) -> PathBuf {
        self.state.join("attempt-history").join(&self.id)
    }

    pub(crate) fn record_trial(&self, value: &Value) -> Result<(), String> {
        let _guard = ATTEMPT_GATE.lock().unwrap_or_else(|e| e.into_inner());
        let mut bytes = serde_json::to_vec(&json!({"at":now_secs(), "trial":value})).map_err(|e|e.to_string())?;
        bytes.push(b'\n');
        let mut file = OpenOptions::new().create(true).append(true)
            .open(self.archive_dir().join("trials.jsonl")).map_err(|e|e.to_string())?;
        file.write_all(&bytes).and_then(|()| file.sync_data()).map_err(|e|e.to_string())
    }

    fn update(&self, f: impl FnOnce(&mut Attempt)) {
        let _guard = ATTEMPT_GATE.lock().unwrap_or_else(|e| e.into_inner());
        let path = self.archive_dir().join("attempt.json");
        let Some(mut a) = read_json::<Attempt>(&path) else { return; };
        // Old server observers can still report after a subsequent load.
        if attempt(&self.state, &self.model_id).is_none_or(|latest| latest.id != self.id) { return; }
        f(&mut a);
        a.updated_at = now_secs();
        if let Err(e) = write_json(&path, &a).and_then(|()| write_json(&model_state_path(&self.state, "attempts", &self.model_id), &a)) {
            eprintln!("[placement] attempt state write failed: {e}");
        }
    }

    pub(crate) fn status(&self, status: &str) {
        self.update(|a| a.status = status.into());
    }

    pub(crate) fn reason(&self, status: &str, detail: &str) {
        self.update(|a| {
            a.status = status.into(); a.detail = Some(detail.into());
            if status == "live_fit_rejected" {
                a.selected = None;
                a.selected_load_mode = None;
                a.selected_pipeline = None;
                a.selection_source = None;
                a.ready = false;
            }
        });
    }

    pub(crate) fn spawned(&self, pid: u32) {
        self.update(|a| {a.pid = Some(pid); a.status="validating_allocation".into();});
    }

    pub(crate) fn verify_actual_gpu_allocation(
        &self, observed: &crate::sidecar::RuntimePlacementReport,
        devices: &[crate::sidecar::PciId], candidate: &AdaptiveCandidate,
        free: &BTreeMap<crate::sidecar::PciId, u64>, phase: &str,
    ) -> Result<Vec<f64>, String> {
        let lower = observed.ordered_gpu_allocation_lower_bound(devices, &candidate.split)?;
        let free_ordered = devices.iter().map(|pci| free.get(pci).copied()
            .ok_or("Incomplete pre-load dedicated VRAM telemetry")).collect::<Result<Vec<_>,_>>()?;
        if let Err(reason) = observed.validate_dedicated_gpu_allocation(free) {
            if lower.iter().zip(&free_ordered).any(|(&m, &f)| !crate::sidecar::dedicated_allocation_fits(m, f)) {
                let required: Vec<u64> = lower.iter().map(|m| (m * 1048576.0).floor() as u64).collect();
                self.record_trial(&json!({"status":"actual_gpu_allocation_exceeds_physical_free",
                    "candidate":candidate,"phase":phase,"pciDevices":devices,
                    "allocatedGpuMiBLowerBound":lower,"requiredGpuBytesLowerBound":required,
                    "physicalFree":free_ordered,"reason":reason}))?;
            }
            return Err(reason);
        }
        Ok(lower)
    }

    pub(crate) fn reject_final_allocation(&self,candidate:&AdaptiveCandidate,reason:&str)->Result<(),String> {
        self.record_trial(&json!({"status":"final_allocation_rejected","candidate":candidate,"reason":reason}))?;
        self.update(|a|{a.status="validating_allocation".into();a.detail=Some(format!("Verified placement failed final allocation: {reason}. Checking saved alternatives."));a.pid=None;});
        Ok(())
    }

    pub(crate) fn ready(&self) {
        self.update(|a| {
            a.ready = true;
            a.status = "ready".into();
        });
    }

    fn pending_path(&self) -> PathBuf {
        model_state_path(&self.state, "recalibration", &self.model_id)
    }

    fn record_phase(&self, name: &str, started: Instant, success: bool) {
        let phase = PhaseTiming { name: name.into(), seconds: started.elapsed().as_secs_f64(), success };
        self.update(|a| a.phases.push(phase));
    }

    // Keep one last real calibration per model, so a warm load does not
    // destroy the diagnostic timings. No unbounded per-attempt history.
    fn finish_preparation(&self, started: Instant, success: bool) {
        let phase = PhaseTiming { name: "preparation_total".into(), seconds: started.elapsed().as_secs_f64(), success };
        self.update(|a| {
            a.phases.push(phase);
            if a.phases.iter().any(|p| p.name == "candidate_scan")
                || a.trials.iter().any(|t| t.timing.is_some() && t.reused_from_attempt.is_none()) {
                if let Err(e) = write_json(&model_state_path(&self.state, "last-calibration-timing", &self.model_id), a) {
                    eprintln!("[placement] calibration timing receipt write failed: {e}");
                }
            }
        });
    }
}

pub(crate) fn request_recalibration(state: &Path, model_id: &str) -> Result<(), String> {
    let _lock = try_lock(&state.join("locks/calibration.lock"))
        .ok_or("A placement check or calibration is running. Try again after it finishes.")?;
    // Queue a new measurement for the next adaptive load, without deleting
    // existing evidence or stopping a resident server.
    write_json(&model_state_path(state, "recalibration", model_id), &true)
        .map_err(|e| e.to_string())
}

pub(crate) fn model_evidence(state: &Path, model_id: &str) -> Value {
    let mut a = attempt(state, model_id);
    if let Some(a) = &mut a {
        if matches!(a.status.as_str(), "checking" | "calibrating" | "calibrating_ram") && now_secs().saturating_sub(a.updated_at) > 60 &&
            try_lock(&state.join("locks/calibration.lock")).is_some() {
            a.status = "interrupted".into();
        }
    }
    let key = a.as_ref().and_then(|a| a.key.as_deref());
    let calibration = key.and_then(|k| profile(state, k));

    let h = key.map(|k| history(state, k));
    let estimated = a.as_ref().and_then(|a| a.context).zip(h.as_ref()).map(|(c, h)| estimate(c, h));
    let journal = a.as_ref().and_then(|a| uuid::Uuid::parse_str(&a.id).ok())
        .map(|id| state.join("attempt-history").join(id.to_string()).join("trials.jsonl"))
        .filter(|path| path.is_file());
    let recovery = a.as_ref().filter(|a| a.status == "no_feasible_placement")
        .zip(journal.as_ref()).and_then(|(a,path)| closest_memory_rejection(a,path));
    json!({
        "attempt": a,
        "calibration": calibration,
        "history": h,
        "estimatedWorkload": estimated,
        "trialJournalPath": journal,
        "nearMiss": recovery,
        "recalibrationRequested": read_json::<bool>(&model_state_path(state, "recalibration", model_id)).unwrap_or(false),
    })
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn key_regex() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"calibration cache fingerprint ([0-9a-f]{64})").unwrap())
}
fn baseline_regex() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| {
        Regex::new(r"graph placement baseline ([\d:]+) target=(\d+) draft=(\d+) fits=([01])")
            .unwrap()
    })
}
fn timing_regex() -> &'static Regex {
    static R: OnceLock<Regex> = OnceLock::new();
    R.get_or_init(|| Regex::new(r"slot\s+print_timing\w*:\s+id\s+(\d+)\s*\|\s*task\s+(-?\d+)\s*\|\s*(prompt eval time|eval time|total time)\s*=\s*[\d.]+\s*ms\s*/\s*(\d+)\s+tokens").unwrap())
}

#[derive(Debug)]
pub(crate) struct Observer {
    state: PathBuf,
    key: String,
    pending: HashMap<(u32, i64), (u32, Option<u32>)>,
}

impl Observer {
    pub(crate) fn new(state: PathBuf, key: String) -> Self {
        Self {state,key,pending:HashMap::new()}
    }

    pub(crate) fn line(&mut self, line: &str) {
        let key=&self.key;
        let Some(c) = timing_regex().captures(line) else {
            return;
        };
        let (Ok(slot), Ok(task), Ok(n)) = (
            c[1].parse::<u32>(),
            c[2].parse::<i64>(),
            c[4].parse::<u32>(),
        ) else {
            return;
        };
        let id = (slot, task);
        match &c[3] {
            "prompt eval time" => {
                self.pending.retain(|k, _| k.0 != slot);
                self.pending.insert(id, (n, None));
            }
            "eval time" => {
                if let Some(p) = self.pending.get_mut(&id) {
                    p.1 = Some(n);
                }
            }
            "total time" => {
                if let Some((prompt, Some(gen))) = self.pending.remove(&id) {
                    if prompt.checked_add(gen) == Some(n) {
                        record(&self.state, key, [prompt, gen]);
                    }
                }
            }
            _ => {}
        }
    }
}

fn split_parse(s: &str) -> Option<Vec<u32>> {
    s.split(':').map(|v| v.parse().ok()).collect()
}
fn split_arg(s: &[u32]) -> String {
    s.iter().map(u32::to_string).collect::<Vec<_>>().join(",")
}

#[cfg(windows)]
mod native {
    use super::*;
    use crate::flint::process_tree::ProcessTreeGuard;
    use std::process::Stdio;
    use tokio::{
        process::{Child, Command},
        time::{sleep, timeout},
    };

    use crate::sidecar::{parse_pci_id as pci_id, query_dedicated_free_by_pci, PciId};

    // One telemetry implementation; return exactly the native PCI order.
    async fn physical_free(devices: &[PciId]) -> Result<Vec<u64>, String> {
        let free = query_dedicated_free_by_pci().await?;
        devices.iter().map(|d| free.get(d).copied().ok_or_else(|| "missing GPU telemetry".to_string())).collect()
    }

    async fn sample_memory(devices: &[(u32,u32,u32,u32)], memory: &mut [ObservedVram]) -> Result<(), String> {
        let free = physical_free(devices).await?;
        for (m, f) in memory.iter_mut().zip(free) {
            m.min_free_bytes = m.min_free_bytes.min(f);
        }
        Ok(())
    }

    // Classify terminal errors from the owned calibration process only.
    fn fatal_cuda_abort(log: &str) -> bool {
        // ggml_cuda_error is [[noreturn]]; its first error line is emitted
        // before the device/function line. Cleanup can truncate the latter.
        log.lines().any(|line|line.contains(" E CUDA error:"))
    }

    fn check_cancelled(cancelled: &impl Fn() -> bool) -> Result<(), String> {
        if cancelled() { Err("cancelled".into()) } else { Ok(()) }
    }

    const CONTEXT_WORKER: &str = "llama-calibrate-context.exe";

    // All adaptive loads require the qualified worker capability.
    // Hash all DLLs that the worker could load.
    pub(super) fn context_worker_supported(launch: &Launch) -> bool {
        if !runtime_supported(launch) { return false; }
        let Some(marker): Option<Capability> = read_json(&launch.cwd.join("context-calibration.json")) else { return false; };
        if !retained_proof_capability(&marker) { return false; }
        let mut required = HashSet::from([
            CONTEXT_WORKER.to_string(), "llama.dll".into(), "llama-common.dll".into(),
            "ggml.dll".into(), "ggml-base.dll".into(), "ggml-cuda.dll".into()
        ]);
        let Ok(entries) = fs::read_dir(&launch.cwd) else { return false; };
        for entry in entries {
            let Ok(entry) = entry else { return false; };
            let name = entry.file_name().to_string_lossy().into_owned();
            if name.to_ascii_lowercase().ends_with(".dll") { required.insert(name); }
        }
        required.len() == marker.files.len() && required.iter().all(|name| {
            marker.files.get(name).is_some_and(|expected| valid_key(expected)
                && hash_file(&launch.cwd.join(name)).as_ref() == Some(expected))
        })
    }

    // Caller holds the launch admission gate and per-state calibration lock.
    // A worker crash, invalid receipt, or resource conflict cannot be mistaken
    // for a rejected configuration; it invalidates the whole screening batch.
    async fn run_context_worker_locked<T: Serialize, R: serde::de::DeserializeOwned>(launch: &Launch, plan: &T,
        report: &AttemptHandle, cancelled: &impl Fn() -> bool) -> Result<R, String> {
        check_cancelled(cancelled)?;
        let dir = report.archive_dir().join(format!("worker-{}",uuid::Uuid::new_v4()));
        fs::create_dir_all(&dir).map_err(|e|e.to_string())?;
        let request = dir.join("request.json");
        let output = dir.join("result.json");
        let log = dir.join("worker.log");
        let request_value=serde_json::to_value(plan).map_err(|e|e.to_string())?;
        let streaming=request_value["schema"]==5;
        let interactive=streaming && request_value["probe"]["interactive"].is_object();
        write_json(&request, plan).map_err(|e| e.to_string())?;
        if fs::metadata(&request).map_err(|e| e.to_string())?.len() > 65536 {
            return Err("context screening request exceeds safe bound".into());
        }
        report.record_trial(&json!({"status":"worker_started","request":request,"result":output,"log":log}))?;
        let stdout = File::create(&output).map_err(|e| e.to_string())?;
        let stderr = File::create(&log).map_err(|e| e.to_string())?;
        let mut command = Command::new(launch.cwd.join(CONTEXT_WORKER));
        command.current_dir(&launch.cwd).arg(&request)
            .stdin(Stdio::null()).stdout(Stdio::from(stdout)).stderr(Stdio::from(stderr))
            .kill_on_drop(true);
        if let Some(path) = &launch.path_env { command.env("PATH", path); }
        if let Some(cuda) = &launch.cuda_visible_devices { command.env("CUDA_VISIBLE_DEVICES", cuda); }
        ProcessTreeGuard::configure_tokio_command(&mut command, 0x08000000);
        let mut child = command.spawn().map_err(|e| e.to_string())?;
        let job = match ProcessTreeGuard::assign_tokio(&child) {
            Ok(job) => job,
            Err(e) => {
                let _ = child.start_kill();
                let _ = child.wait().await;
                return Err(format!("context worker process ownership: {e}"));
            }
        };
        let started = Instant::now();
        let mut exited=false;
        let outcome = loop {
            if cancelled() { break Err("cancelled".to_string()); }
            // An interactive worker is doing real inference. A legitimate
            // slow sole finalist must not be terminated by a wall clock.
            // Metadata-only workers retain their existing watchdog.
            if !interactive && started.elapsed() > Duration::from_secs(300) {
                break Err("context screening timeout".into());
            }
            let bounded = |p: &Path, max| fs::metadata(p).is_ok_and(|m| m.len() <= max);
            if !bounded(&output, MAX_JSON) || !bounded(&log, MAX_LOG) {
                break Err("context screening output exceeds safe bound or is unavailable".into());
            }
            match child.try_wait() {
                Ok(Some(status)) => {exited=true;break if status.success(){Ok(())}else{Err(format!("context screening worker exited: {status}"))};},
                Ok(None) => sleep(Duration::from_millis(200)).await,
                Err(e) => break Err(e.to_string()),
            }
        };
        drop(job);
        let _ = child.start_kill();
        timeout(Duration::from_secs(10), child.wait()).await
            .map_err(|_| "context screening worker did not exit".to_string())?
            .map_err(|e| e.to_string())?;
        report.record_trial(&json!({"status":"worker_finished","request":request,"result":output,"log":log,
            "success":outcome.is_ok(),"detail":outcome.as_ref().err()}))?;
        if cancelled() { return Err("cancelled".into()); }
        if streaming {
            let fatal_oom=if outcome.is_err() && exited {
                let logs=fs::read_to_string(&log).unwrap_or_default();
                logs.contains("CUDA error: out of memory")
            }else{false};
            let interrupted=outcome.is_err();
            let data=fs::read_to_string(&output).map_err(|e|e.to_string())?;
            let mut receipt=if interrupted {
                data.lines().rev().find_map(|line|serde_json::from_str::<Value>(line).ok())
            }else{
                data.lines().last().and_then(|line|serde_json::from_str::<Value>(line).ok())
            }.ok_or_else(||if fatal_oom {"fatal CUDA OOM before any retained probe receipt".to_string()}
                else {outcome.as_ref().err().cloned().unwrap_or_else(||"invalid retained context screening receipt".into())})?;
            if interrupted {receipt["interrupted"]=json!(if fatal_oom{"fatal_cuda_oom"}else{"worker_error"});}
            return serde_json::from_value(receipt).map_err(|e|e.to_string());
        }
        outcome?;
        read_json(&output).ok_or("invalid context screening receipt".into())
    }

    #[cfg(test)]
    mod guard_tests {
        use super::*;

        #[test]
        fn adaptive_requires_retained_allocation_proof_capability() {
            for (protocol,proof,expected) in [
                ("context-calibration-v6",true,false),
                ("context-calibration-v7",false,false),
                ("context-calibration-v7",true,false),
                ("context-calibration-v8",false,false),
                ("context-calibration-v8",true,true),
            ] {
                let marker:Capability=serde_json::from_value(json!({"schema":1,"protocol":protocol,
                    "files":{},"retainedAllocationProof":proof,"retainedPipelineBatch":proof,"retainedInteractiveComparison":proof,"retainedVisionExecution":proof})).unwrap();
                assert_eq!(retained_proof_capability(&marker),expected);
            }
            let installed_old:Capability=serde_json::from_value(json!({"schema":1,"protocol":"context-calibration-v7",
                "files":{},"embeddedMtpRetainedWeights":true})).unwrap();
            assert!(!retained_proof_capability(&installed_old));
        }

        #[tokio::test]
        async fn old_retained_runtime_cannot_promote_a_single_unproven_finalist() {
            let dir=tempfile::tempdir().unwrap();
            let launch=Launch{executable:dir.path().join("llama-server.exe"),cwd:dir.path().to_owned(),
                args:vec![],state:dir.path().join("state"),path_env:None,cuda_visible_devices:None};
            write_json(&launch.cwd.join("context-calibration.json"),&json!({
                "schema":1,"protocol":"context-calibration-v7","files":{},"embeddedMtpRetainedWeights":true
            })).unwrap();
            let report=AttemptHandle::start(dir.path(),"old-retained-runtime");
            let candidate=AdaptiveCandidate{context:1048576,split:vec![16,9],mmap:"none".into(),pipeline:Some(false)};
            let identity=Identity{baseline:vec![16,9],native_proportional:None,devices:vec![(0,1,0,0),(0,17,0,0)],native_fingerprint:None};
            let result=schedule_candidates(&launch,vec![candidate],&identity,&["CUDA0".into(),"CUDA1".into()],
                &MetadataCache::default(),&OnceLock::new(),&std::sync::Mutex::new(HashMap::new()),&ContextEstimateCorrection::default(),INTERACTIVE_SHAPE,&HashSet::new(),true,0,true,None,&MinimumProbeHistory::new(),&[],&ContentionSnapshot::default,&report,&||false).await;
            assert!(result.unwrap_err().contains("retained interactive-comparison runtime"));
        }

        #[test]
        fn external_mtp_proportional_seed_retains_native_geometry() {
            let log="common_fit_graph_placement: external MTP combined-memory seed 27:14 (proportional 26:15)";
            assert_eq!(native_mtp_proportional(log,&[27,14]).unwrap(),Some(vec![26,15]));
            assert_eq!(native_mtp_proportional("",&[27,14]).unwrap(),None);
            assert!(native_mtp_proportional(log,&[25,16]).is_err());
            assert!(native_mtp_proportional(&log.replace("26:15","26:14"),&[27,14]).is_err());
        }

        #[test]
        fn unresolved_retained_outcome_does_not_promote_unknown_candidates() {
            let outcome=DiscoveryOutcome{unresolved:true,..Default::default()};
            assert!(outcome.finalists.is_empty());
            assert!(outcome.unresolved);
            assert!(!outcome.rejected);
        }

        #[test]
        fn fatal_cuda_abort_is_distinct_from_recoverable_allocation_failure() {
            assert!(fatal_cuda_abort("0.08.317.719 E CUDA error: an internal operation failed\n0.08.317.727 E   current device: 0, in function ggml_cuda_mul_mat_cublas_impl at ggml-cuda.cu:2112"));
            assert!(fatal_cuda_abort("0.08 E CUDA error: out of memory"));
            assert!(!fatal_cuda_abort("0.08 E ggml_backend_cuda_buffer_type_alloc_buffer: cudaMalloc failed: out of memory"));
            assert!(!fatal_cuda_abort("0.08 E graph_reserve: failed to allocate compute buffers\n0.09 W retrying without pipeline parallelism"));
        }

        #[test]
        fn cancellation_is_independent_of_other_processes() {
            assert!(check_cancelled(&|| false).is_ok());
            assert_eq!(check_cancelled(&|| true).unwrap_err(), "cancelled");
        }
    }

    struct Owned {
        child: Child,
        job: Option<ProcessTreeGuard>,
        log: tempfile::NamedTempFile,
        port: u16,
        auth: String,
        }

    impl Owned {
        async fn launch(
            launch: &Launch,
            e: &Eligible,
            prep: &Prepared,
            split: Option<&[u32]>,
            probe_only: bool,
            partial: bool,
        ) -> Result<Self, String> {
            let listener =
                std::net::TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
            let port = listener.local_addr().map_err(|e| e.to_string())?.port();
            drop(listener);
            let auth = format!(
                "{}{}",
                uuid::Uuid::new_v4().simple(),
                uuid::Uuid::new_v4().simple()
            );
            let log = tempfile::NamedTempFile::new_in(&launch.state).map_err(|e| e.to_string())?;
            let stdout = log.reopen().map_err(|e| e.to_string())?;
            let stderr = stdout.try_clone().map_err(|e| e.to_string())?;
            let mut command = Command::new(&launch.executable);
            command
                .current_dir(&launch.cwd)
                .args(&e.private_args)
                .args([
                    "--host",
                    "127.0.0.1",
                    "--port",
                    &port.to_string(),
                    "--api-key",
                    &auth,
                    "--no-ui",
                    "--cors-origins",
                    "http://127.0.0.1",
                    "--log-verbosity",
                    "4",
                ])
                .envs(prep.environment())
                .env_remove("LLAMA_FIT_CACHE_CALIBRATE")
                .env_remove("LLAMA_FIT_CACHE_QUICK_PLAN")
                .env_remove("LLAMA_FIT_CACHE_PROBE_ONLY")
                .stdin(Stdio::null())
                .stdout(Stdio::from(stdout))
                .stderr(Stdio::from(stderr))
                .kill_on_drop(true);
            if let Some(path) = &launch.path_env {
                command.env("PATH", path);
            }
            if let Some(cuda) = &launch.cuda_visible_devices {
                command.env("CUDA_VISIBLE_DEVICES", cuda);
            }
            if probe_only {
                command.env("LLAMA_FIT_CACHE_PROBE_ONLY", "1");
            }
            if let Some(split) = split {
                let layers = if partial { split.iter().sum::<u32>().to_string() } else { "all".into() };
                command.args([
                    "--fit",
                    "off",
                    "-ngl",
                    &layers,
                    "--tensor-split",
                    &split_arg(split),
                ]);
            }
            ProcessTreeGuard::configure_tokio_command(&mut command, 0x08000000);
            let mut child = command.spawn().map_err(|e| e.to_string())?;
            let job = match ProcessTreeGuard::assign_tokio(&child) {
                Ok(job) => job,
                Err(e) => {
                    let _ = child.start_kill();
                    let _ = child.wait().await;
                    return Err(format!("calibration process ownership: {e}"));
                }
            };
            Ok(Self {
                child,
                job: Some(job),
                log,
                port,
                auth,
            })
        }

        fn log(&self) -> Result<String, String> {
            let f = File::open(self.log.path()).map_err(|e| e.to_string())?;
            if f.metadata().map_err(|e| e.to_string())?.len() > MAX_LOG {
                return Err("calibration log exceeds safe bound".into());
            }
            let mut bytes = Vec::new();
            f.take(MAX_LOG + 1)
                .read_to_end(&mut bytes)
                .map_err(|e| e.to_string())?;
            Ok(String::from_utf8_lossy(&bytes).into_owned())
        }

        fn check(&mut self, cancelled: &impl Fn() -> bool) -> Result<(), String> {
            if cancelled() {
                return Err("cancelled".into());
            }
            if self.child.try_wait().map_err(|e| e.to_string())?.is_some() {
                return Err("calibration server exited".into());
            }
            Ok(())
        }

        async fn stop(&mut self) -> Result<(), String> {
            drop(self.job.take());
            let _ = self.child.start_kill();
            timeout(Duration::from_secs(10), self.child.wait())
                .await
                .map_err(|_| "calibration process did not exit".to_string())?
                .map_err(|e| e.to_string())?;
            Ok(())
        }

        async fn request(
            &mut self,
            client: &reqwest::Client,
            path: &str,
            body: Option<Value>,
            cancelled: &impl Fn() -> bool,
            deadline: Option<Duration>,
        ) -> Result<Value, String> {
            let url = format!("http://127.0.0.1:{}{}", self.port, path);
            let request = if let Some(body) = body {
                client.post(url).json(&body)
            } else {
                client.get(url)
            };
            let request = request.bearer_auth(&self.auth);
            let request = match deadline {Some(limit)=>request.timeout(limit),None=>request};
            let future = async {
                request
                    .send()
                    .await
                    .map_err(|e| e.to_string())?
                    .error_for_status()
                    .map_err(|e| e.to_string())?
                    .json::<Value>()
                    .await
                    .map_err(|e| e.to_string())
            };
            tokio::pin!(future);
            // A fixed interval, not a timer restarted on arbitrary IO.
            let mut tick = tokio::time::interval(Duration::from_millis(200));
            loop {
                tokio::select! {
                    value=&mut future=>return value,
                    _=tick.tick()=>self.check(cancelled)?,
                }
            }
        }

        async fn ready(
            &mut self,
            client: &reqwest::Client,
            cancelled: &impl Fn() -> bool,
        ) -> Result<(), String> {
            let start = Instant::now();
            while start.elapsed() < Duration::from_secs(120) {
                self.check(cancelled)?;
                if self
                    .request(client, "/health", None, cancelled, Some(Duration::from_secs(2)))
                    .await
                    .ok()
                    .and_then(|j| j["status"].as_str().map(str::to_owned))
                    .as_deref()
                    == Some("ok")
                {
                    return Ok(());
                }
                sleep(Duration::from_millis(200)).await;
            }
            Err("calibration server readiness timeout".into())
        }
    }

    impl Drop for Owned {
        fn drop(&mut self) {
            drop(self.job.take());
            let _ = self.child.start_kill();
        }
    }

    #[derive(Debug)]
    struct Identity {
        baseline: Vec<u32>,
        native_proportional: Option<Vec<u32>>,
        devices: Vec<(u32,u32,u32,u32)>,
        native_fingerprint: Option<String>,
    }

    // The external-MTP native probe measures a proportional placement and
    // its combined-memory alternative against PCI-mapped driver budgets.
    // Keep the measured proportional geometry: recomputing from later
    // NVML free bytes can yield a different cut, discarding a viable seed.
    fn native_mtp_proportional(log: &str, baseline: &[u32]) -> Result<Option<Vec<u32>>, String> {
        static R: OnceLock<Regex> = OnceLock::new();
        let pattern=R.get_or_init(|| Regex::new(r"external MTP combined-memory seed ([\d:]+) \(proportional ([\d:]+)\)").unwrap());
        let mut rows=log.lines().filter(|l|l.contains("external MTP combined-memory seed"));
        let Some(line)=rows.next() else{return Ok(None);};
        if rows.next().is_some(){return Err("duplicate external MTP seed evidence".into());}
        let capture=pattern.captures(line).ok_or("invalid external MTP seed evidence")?;
        let selected=split_parse(&capture[1]).ok_or("invalid external MTP combined seed")?;
        let proportional=split_parse(&capture[2]).ok_or("invalid external MTP proportional seed")?;
        let total=baseline.iter().try_fold(0u32,|sum,&n|sum.checked_add(n));
        if selected!=baseline || proportional.len()!=baseline.len() || total.is_none()
            || proportional.iter().try_fold(0u32,|sum,&n|sum.checked_add(n))!=total {
            return Err("external MTP seed geometry differs from native baseline".into());
        }
        Ok(Some(proportional))
    }

    async fn probe(
        launch: &Launch,
        e: &Eligible,
        prep: &Prepared,
        cancelled: &impl Fn() -> bool,
    ) -> Result<Identity, String> {
        let mut server = Owned::launch(launch, e, prep, None, true, false).await?;
        let start = Instant::now();
        let result = async {
            while start.elapsed() < Duration::from_secs(30) {
                let log = server.log()?;
                if log.contains("placement probe finished") {
                    let fingerprint=key_regex().captures(&log).ok_or("native identity unavailable")?[1].to_owned();
                    let b = baseline_regex().captures(&log).ok_or("missing baseline")?;
                    let baseline = split_parse(&b[1]).ok_or("invalid baseline")?;
                    static DEV: OnceLock<Regex> = OnceLock::new();
                    let mut devices = vec![None; baseline.len()];
                    for d in DEV.get_or_init(|| Regex::new(r"placement device (\d+) pci=(\S+)").unwrap()).captures_iter(&log) {
                        let i: usize = d[1].parse().map_err(|_| "invalid GPU ordinal")?;
                        let id = pci_id(&d[2]).ok_or("invalid GPU PCI identity")?;
                        let entry = devices.get_mut(i).ok_or("invalid GPU ordinal")?;
                        if entry.is_some_and(|v| v != id) { return Err("GPU identity changed".into()); }
                        *entry = Some(id);
                    }
                    let devices: Vec<_> = devices.into_iter().collect::<Option<_>>().ok_or("incomplete GPU PCI identity")?;
                    if devices.iter().collect::<HashSet<_>>().len() != devices.len() { return Err("duplicate GPU PCI identity".into()); }
                    let native_proportional=if e.mtp && e.draft {native_mtp_proportional(&log,&baseline)?}else{None};
                    return Ok(Identity {
                        baseline,
                        native_proportional,
                        devices,
                        native_fingerprint:Some(fingerprint),
                    });
                }
                if cancelled() { return Err("cancelled".into()); }
                if fatal_cuda_abort(&log) { return Err("native probe hit a fatal CUDA error".into()); }
                if server.child.try_wait().map_err(|e|e.to_string())?.is_some() {
                    // The native probe flushes before exiting; re-read once
                    // after observing exit to avoid racing the final marker.
                    let log = server.log()?;
                    if log.contains("placement probe finished") { continue; }
                    return Err("native probe exited before reporting its plan".into());
                }
                if log.contains("calibration cache unavailable")
                    || log.contains("graph placement skipped")
                {
                    return Err("native identity unavailable".into());
                }
                sleep(Duration::from_millis(100)).await;
            }
            Err("identity probe timed out".into())
        }
        .await;
        server.stop().await?;
        result.map_err(|err: String| {
            if err != "cancelled" && server.log().is_ok_and(|log| fatal_cuda_abort(&log)) {
                "native probe hit a fatal CUDA error".into()
            } else { err }
        })
    }

    async fn probe_checked(
        launch: &Launch,
        e: &Eligible,
        prep: &Prepared,
        cancelled: &impl Fn() -> bool,
    ) -> Result<Identity, String> {
        check_cancelled(cancelled)?;
        probe(launch, e, prep, cancelled).await
    }

    #[derive(Debug)]
    struct Measurement {
        rate: Rate,
        prompt_hash: String,
        host_mib: f64,
        allocation_notes: String,
        host_buffer_bytes: Option<u64>,
        geometry_verified: bool,
    }


    fn full_gpu(log: &str) -> Option<usize> {
        static R: OnceLock<Regex> = OnceLock::new();
        let r = R.get_or_init(|| Regex::new(r"offloaded (\d+)/(\d+) layers to GPU").unwrap());
        let rows: Vec<_> = r.captures_iter(log).collect();
        (!rows.is_empty() && rows.iter().all(|c| c[1] == c[2])).then_some(rows.len())
    }

    fn placement_report(log:&str)->crate::sidecar::RuntimePlacementReport {
        let mut observer=crate::sidecar::RuntimePlacementObserver::default();
        for line in log.lines() { observer.line(line); }
        observer.report
    }

    fn verify_actual_gpu_allocation(
        observed: &crate::sidecar::RuntimePlacementReport, identity: &Identity,
        candidate: &AdaptiveCandidate, free: &[u64], report: &AttemptHandle, phase: &str,
    ) -> Result<Vec<f64>, String> {
        if free.len() != identity.devices.len() { return Err("Incomplete pre-load dedicated VRAM telemetry".into()); }
        let by_pci: BTreeMap<_, _> = identity.devices.iter().copied().zip(free.iter().copied()).collect();
        report.verify_actual_gpu_allocation(observed, &identity.devices, candidate, &by_pci, phase)
    }

    fn target_layer_split(report:&crate::sidecar::RuntimePlacementReport,device_count:usize)->Option<(u32,u32,Vec<u32>)> {
        if report.layer_split_not_applicable { return None; }
        let observed=report.layer_split.as_ref()?;
        let cpu=*observed.devices.get("CPU")?;
        let expected_names:HashSet<_>=std::iter::once("CPU".to_owned())
            .chain((0..device_count).map(|i|format!("CUDA{i}"))).collect();
        if observed.devices.keys().cloned().collect::<HashSet<_>>()!=expected_names { return None; }
        let cuda=(0..device_count).map(|i|observed.devices.get(&format!("CUDA{i}")).copied()).collect::<Option<Vec<_>>>()?;
        Some((observed.total,cpu,cuda))
    }

    fn target_model_buffers(report:&crate::sidecar::RuntimePlacementReport,device_count:usize)->Option<(f64,Vec<f64>)> {
        if report.model_buffers_mib.is_empty() { return None; }
        let mut host=0.;
        let mut gpu=vec![0.;device_count];
        for (name,mib) in report.combined_model_buffers_mib() {
            if !mib.is_finite() || mib<0. { return None; }
            if name.starts_with("CPU") || name=="Host" || name=="CUDA_Host" {
                host+=mib;
            } else if let Some(ordinal)=name.strip_prefix("CUDA").and_then(|n|n.parse::<usize>().ok()) {
                if ordinal>=device_count { return None; }
                gpu[ordinal]+=mib;
            } else { return None; }
        }
        if let Some(mapped)=report.verified_file_backed_model_bytes() {
            host += mapped as f64/1048576. - report.combined_model_buffers_mib().get("CPU_Mapped").copied().unwrap_or(0.);
        }
        (host.is_finite() && gpu.iter().all(|m|m.is_finite())).then_some((host,gpu))
    }

    fn verified_geometry(e:&Eligible, report:&crate::sidecar::RuntimePlacementReport)->bool {
        let arg=|flag:&str|e.private_args.windows(2).find(|a|canonical_flag(&a[0])==flag).map(|a|a[1].as_str());
        let parallel=arg("--parallel").and_then(|n|n.parse::<u32>().ok());
        let unified=e.private_args.iter().any(|a|a=="--kv-unified");
        report.total_context==Some(e.context) && report.context_per_sequence==Some(e.request_context)
            && report.parallel_slots==parallel && report.kv_unified==Some(unified)
            && !report.cache_precisions.is_empty()
            && report.cache_precisions.iter().all(|(k,v)|Some(k.as_str())==arg("--cache-type-k") && Some(v.as_str())==arg("--cache-type-v"))
            && report.verified_lookup_placement(&e.private_args)
            && match arg("--load-mode") {Some("none")=>report.effective_mmap==Some(false),Some("mmap")=>report.effective_mmap==Some(true),_=>true}
    }

    fn partial_gpu(log: &str, expected: u32, full: u32, draft: bool) -> bool {
        static R: OnceLock<Regex> = OnceLock::new();
        let r = R.get_or_init(|| Regex::new(r"offloaded (\d+)/(\d+) layers to GPU").unwrap());
        let mut rows = r.captures_iter(log);
        let target = rows.next().is_some_and(|c| c[1].parse::<u32>().ok() == Some(expected)
            && c[2].parse::<u32>().ok() == Some(full) && expected < full && expected > 0);
        target && (!draft || rows.next().is_some_and(|c| c[1] == c[2])) && rows.next().is_none()
    }

    pub(super) fn host_buffer_bytes(log: &str, verified_mapped:Option<u64>) -> Option<u64> {
        static R: OnceLock<Regex> = OnceLock::new();
        let mut total = 0f64;
        for c in R.get_or_init(|| Regex::new(r"(CPU[^\s]*|CUDA_Host) (model|compute|KV|RS|output) buffer size =\s*([\d.]+) MiB").unwrap()).captures_iter(log) {
            if verified_mapped.is_some() && &c[1]=="CPU_Mapped" && &c[2]=="model" {continue;}
            total += c[3].parse::<f64>().ok()?;
        }
        let bytes = (total * 1048576.).ceil();
        (bytes.is_finite() && bytes > 0. && bytes < u64::MAX as f64).then_some(bytes as u64)
    }

    async fn benchmark_environment(devices:&[PciId],contention:&impl Fn()->ContentionSnapshot)->BenchmarkEnvironment {
        let gpu_utilization=crate::sidecar::query_gpu_utilization_by_pci().await.ok()
            .and_then(|rows|devices.iter().map(|id|rows.get(id).copied()).collect::<Option<Vec<_>>>());
        BenchmarkEnvironment{pool:contention(),gpu_utilization}
    }

    async fn measure(
        launch: &Launch,
        e: &Eligible,
        prep: &Prepared,
        identity: &Identity,
        shape: [u32; 2],
        split: &[u32],
        client: &reqwest::Client,
        cancelled: &impl Fn() -> bool,
        partial: bool,
        contention:&impl Fn()->ContentionSnapshot,
        report: &AttemptHandle,
    ) -> (Result<Measurement, String>, TrialTiming) {
        let mut clock = TrialClock::new();
        let result = measure_inner(launch, e, prep, identity, shape, split, client, cancelled, partial, contention, report, &mut clock).await;
        let timing = clock.finish(result.is_ok());
        (result, timing)
    }

    async fn measure_inner(
        launch: &Launch,
        e: &Eligible,
        prep: &Prepared,
        identity: &Identity,
        shape: [u32; 2],
        split: &[u32],
        client: &reqwest::Client,
        cancelled: &impl Fn() -> bool,
        partial: bool,
        contention:&impl Fn()->ContentionSnapshot,
        report: &AttemptHandle,
        clock: &mut TrialClock,
    ) -> Result<Measurement, String> {
        if shape!=INTERACTIVE_SHAPE {return Err("Invalid interactive measurement shape (expected 256 uncached prompt, 64 generated)".into());}
        let free = physical_free(&identity.devices).await?;
        let candidate = AdaptiveCandidate { context:e.context, split:split.to_vec(),
            mmap:e.private_args.windows(2).find(|a| a[0]=="--load-mode").map(|a|a[1].clone()).ok_or("missing trial load mode")?,
            pipeline:e.pipeline_parallelism };
        let before=benchmark_environment(&identity.devices,contention).await;
        let mut conditions=BenchmarkConditions{shape,before,observed_pool:vec![],after:None};
        let mut memory: Vec<_> = free.iter().copied().map(|free| ObservedVram {
            start_free_bytes: free,
            min_free_bytes: free,
            reserve_bytes: 0,
        }).collect();
        clock.next("startup");
        let mut server =
            Owned::launch(launch, e, prep, Some(split), false, partial).await?;
        let mut result=async {
            server.ready(client,cancelled).await?;
            server.check(cancelled)?;
            clock.next("setup");
            let log=server.log()?;
            let actual=&log;
            let offloads = if partial {
                if !partial_gpu(actual, split.iter().sum(), identity.baseline.iter().sum(), e.draft) {
                    return Err("partial calibration did not achieve the requested GPU layer count".into());
                }
                if e.draft { 2 } else { 1 }
            } else { full_gpu(actual).ok_or("calibration did not achieve full layer residency")? };
            if offloads!=if e.draft {2} else {1} { return Err("calibration target/draft mismatch".into()); }
            let observed=placement_report(actual);
            let mut allocated_gpu_mib_lower_bound = verify_actual_gpu_allocation(&observed, identity, &candidate, &free, report, "readiness")?;
            let full=identity.baseline.iter().sum::<u32>();
            let (observed_total,observed_cpu,observed_split)=target_layer_split(&observed,identity.devices.len())
                .ok_or("calibration did not report target layer placement")?;
            let expected_cpu=full.saturating_sub(split.iter().sum());
            if observed_total!=full || observed_split!=split || observed_cpu!=expected_cpu {
                return Err("calibration target layer placement differs from the trial".into());
            }
            let pipeline=observed.pipeline_parallelism.ok_or("calibration did not report effective pipeline parallelism")?;
            if e.pipeline_parallelism.is_some_and(|requested|requested!=pipeline) {
                return Err(format!("runtime did not honor requested pipeline parallelism ({})",if e.pipeline_parallelism==Some(true){"enabled"}else{"disabled"}));
            }
            // A reduced context is not an apples-to-apples calibration.
            static CTX:OnceLock<Regex>=OnceLock::new();
            let contexts:Vec<u32>=CTX.get_or_init(||Regex::new(r"llama_context: n_ctx\s+=\s*(\d+)").unwrap())
                .captures_iter(actual).filter_map(|c|c[1].parse().ok()).collect();
            if contexts.len()!=if e.mtp {2} else {offloads} || contexts.iter().any(|&n|n!=e.context) {
                return Err("calibration context changed".into());
            }
            let (host_mib,gpu_model_mib)=target_model_buffers(&observed,identity.devices.len())
                .ok_or("calibration did not report target model buffers")?;
            if observed_split.iter().zip(&gpu_model_mib).any(|(&layers,&mib)|layers>0 && mib<=0.) {
                return Err("calibration did not report a GPU model buffer for an assigned device".into());
            }
            let file_backed_model_bytes=observed.verified_file_backed_model_bytes();
            let host_buffer_bytes=host_buffer_bytes(actual,file_backed_model_bytes);
            let geometry_verified=verified_geometry(e,&observed);
            if e.mtp && !observed.verified_mtp(&e.private_args) {
                return Err("calibration did not verify active MTP context geometry".into());
            }
            sample_memory(&identity.devices, &mut memory).await?;
            let phrase=server.request(client,"/tokenize",Some(json!({"content":BENCHMARK_PHRASE,"add_special":false})),cancelled,Some(Duration::from_secs(30))).await?;
            let suffix=server.request(client,"/tokenize",Some(json!({"content":BENCHMARK_SUFFIX,"add_special":false})),cancelled,Some(Duration::from_secs(30))).await?;
            let prompt=interactive_prompt_tokens(&phrase,&suffix)?;
            let prompt_hash=format!("{:x}",Sha256::digest(serde_json::to_vec(&prompt).map_err(|e|e.to_string())?));
            clock.next("inference");
            let body=json!({"prompt":prompt,"n_predict":shape[1],"temperature":0,"seed":12345,"ignore_eos":true,"cache_prompt":false,"return_tokens":true});
            conditions.observe(contention());
            let (prefill,decode)={
                check_cancelled(cancelled)?;
                let before=physical_free(&identity.devices).await?;
                let host_before=host_available_bytes();
                let started=Instant::now();
                conditions.observe(contention());
                let response = {
                    // Permit a legitimate slow sample to complete. Cancellation
                    // is scoped to this owned worker; never publish partial rates.
                    let request=server.request(client,"/completion",Some(body.clone()),cancelled,None);
                    tokio::pin!(request);
                    let mut tick=tokio::time::interval(Duration::from_secs(1));
                    loop {
                        tokio::select! {
                            result=&mut request => break result?,
                            _=tick.tick() => {sample_memory(&identity.devices,&mut memory).await?;conditions.observe(contention());},
                        }
                    }
                };
                sample_memory(&identity.devices,&mut memory).await?;
                server.check(cancelled)?;
                let observed_sample = placement_report(&server.log()?);
                let sample_bound=verify_actual_gpu_allocation(&observed_sample, identity, &candidate, &free, report, "benchmark_sample")?;
                // Retain the strongest actual bound from readiness and inference.
                for (bound, sample) in allocated_gpu_mib_lower_bound.iter_mut().zip(sample_bound) {
                    *bound=bound.max(sample);
                }
                let rates=validated_completion_rates(&response,shape)?;
                let draft_counts=if e.mtp {
                    let proposed=response["timings"]["draft_n"].as_u64().ok_or("missing MTP proposal count")?;
                    let accepted=response["timings"]["draft_n_accepted"].as_u64().ok_or("missing MTP acceptance count")?;
                    if proposed==0 || accepted>proposed {return Err("invalid MTP draft counts".into());}
                    Some([proposed,accepted])
                }else{None};
                conditions.observe(contention());
                report.record_trial(&json!({"status":"benchmark_sample","context":e.context,"split":split,
                    "loadMode":e.private_args.windows(2).find(|p|p[0]=="--load-mode").map(|p|p[1].as_str()),
                    "pipeline":pipeline,"sample":1,"shape":shape,"promptHash":prompt_hash,
                    "prefillTps":rates.0,"decodeTps":rates.1,"draftCounts":draft_counts,"elapsedSeconds":started.elapsed().as_secs_f64(),
                    "allocatedGpuMiBLowerBound":allocated_gpu_mib_lower_bound,
                    "physicalFreeBefore":before,"physicalFreeAfter":physical_free(&identity.devices).await?,
                    "hostAvailableBefore":host_before,"hostAvailableAfter":host_available_bytes(),"conditions":conditions}))?;
                rates
            };
            clock.next("validation");
            if e.private_args.iter().any(|a|a=="--mmproj") {
                let props=server.request(client,"/props",None,cancelled,Some(Duration::from_secs(30))).await?;
                let observed=placement_report(&server.log()?);
                if let Some(body)=crate::sidecar::vision_probe_body(&props,observed.vision_probe_size)? {
                    let response=server.request(client,"/completion",Some(body),cancelled,None).await?;
                    crate::sidecar::validate_vision_response(&response)?;
                    let after=placement_report(&server.log()?);
                    if after.projector_generation<=observed.projector_generation {return Err("Missing calibration image allocation snapshot".into());}
                    let bound=verify_actual_gpu_allocation(&after,identity,&candidate,&free,report,"benchmark_vision_execution")?;
                    for (peak,n) in allocated_gpu_mib_lower_bound.iter_mut().zip(bound){*peak=peak.max(n);}
                    sample_memory(&identity.devices,&mut memory).await?;
                    report.record_trial(&json!({"status":"benchmark_vision_execution","candidate":candidate,"visionProbeSize":observed.vision_probe_size,"allocatedGpuMiBLowerBound":allocated_gpu_mib_lower_bound}))?;
                }
            }
            if !memory.iter().zip(split).all(|(m, &n)| m.valid(n)) {
                return Err("incomplete observed GPU residency evidence".into());
            }
            let allocation_notes = log.lines().filter(|line| {
                line.contains("pipeline parallelism") || line.contains("compute buffer size")
                    || line.contains("model buffer size") || line.contains("KV buffer size")
            }).take(24).map(|line| line.chars().take(240).collect::<String>()).collect::<Vec<_>>().join("\n");
            Ok(Measurement{rate:Rate{context:e.context,split:observed_split,prefill_tps:prefill,decode_tps:decode,samples:1,sample_pairs:vec![],qualified:false,conditions:None,memory,
                pipeline_parallelism:Some(pipeline),host_model_mib:Some(host_mib),file_backed_model_bytes,gpu_model_mib,
                allocation_pci:identity.devices.clone(),allocated_gpu_mib_lower_bound,
                load_mode:None,host_required_bytes:None},prompt_hash,host_mib,allocation_notes,host_buffer_bytes,geometry_verified})
        }.await;
        clock.end(result.is_ok());
        clock.next("cleanup");
        let stopped = server.stop().await;
        clock.end(stopped.is_ok());
        stopped?;
        conditions.after=Some(benchmark_environment(&identity.devices,contention).await);
        if let Ok(m)=&mut result {
            m.rate.conditions=Some(conditions.clone());
            m.rate.sample_pairs.push(BenchmarkSample{id:uuid::Uuid::new_v4().to_string(),prefill_tps:m.rate.prefill_tps,decode_tps:m.rate.decode_tps,conditions:conditions.clone()});
        }
        report.record_trial(&json!({"status":"benchmark_conditions","candidate":candidate,"conditions":conditions}))?;
        let native_log=report.archive_dir().join(format!("native-trial-{}.log",uuid::Uuid::new_v4()));
        fs::copy(server.log.path(),&native_log).map_err(|e|format!("persist native trial log: {e}"))?;
        report.record_trial(&json!({"status":"native_log","split":split,"context":e.context,
            "loadMode":e.private_args.windows(2).find(|p|p[0]=="--load-mode").map(|p|p[1].as_str()),
            "pipeline":e.pipeline_parallelism,"path":native_log}))?;
        result.map_err(|e: String| {
            // Read the private log after cleanup to classify terminal CUDA errors.
            let log=server.log().unwrap_or_default();
            let e=if e != "cancelled" && fatal_cuda_abort(&log) {
                "calibration server hit a fatal CUDA error".into()
            } else { e };
            let notes = log.lines().filter(|line| {
                line.contains("out of memory") || line.contains("failed to allocate")
                    || line.contains("cudaMalloc failed") || line.contains("wrong shape")
                    || line.contains("failed to initialize the context")
                    || line.contains(" E CUDA error:")
                    || line.contains(" E   current device:")
            }).take(8).map(|line| line.chars().take(240).collect::<String>()).collect::<Vec<_>>().join("\n");
            if e=="cancelled" {e}
            else if notes.is_empty() {
                let tail=log.lines().rev().take(6).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");
                if tail.is_empty(){e}else{format!("{e}\nLast native progress:\n{tail}")}
            } else { format!("{e}\n{notes}") }
        })
    }

    fn candidate_launch(launch:&Launch, c:&AdaptiveCandidate)->Launch {
        let mut trial=launch.clone();
        set_value_arg(&mut trial.args,"--ctx-size",&c.context.to_string());
        set_value_arg(&mut trial.args,"--load-mode",&c.mmap);
        set_value_arg(&mut trial.args,"--pipeline-parallelism",match c.pipeline {Some(true)=>"enabled",Some(false)=>"disabled",None=>"auto"});
        set_value_arg(&mut trial.args,"--fit-target","0");
        trial
    }

    type MetadataCache = std::sync::Mutex<HashMap<AdaptiveCandidate,Vec<ContextMemoryRow>>>;

    async fn estimate_batch(launch:&Launch, candidates:&[AdaptiveCandidate], identity:&Identity, names:&[String],
        report:&AttemptHandle,cancelled:&impl Fn()->bool)->Result<Vec<(AdaptiveCandidate,Vec<ContextMemoryRow>)>,String> {
        let c=candidates.first().ok_or("empty metadata batch")?;
        if candidates.iter().any(|other|other.context!=c.context || other.mmap!=c.mmap || other.pipeline!=c.pipeline) {
            return Err("metadata batch has inconsistent execution geometry".into());
        }
        let trial=candidate_launch(launch,c);
        let splits:Vec<_>=candidates.iter().map(|c|c.split.clone()).collect();
        let plan=placement_estimate_plan(&trial,&splits,names).ok_or("native metadata worker cannot represent requested geometry")?;
        let receipt:PlacementEstimateResult=run_context_worker_locked(&trial,&plan,report,cancelled).await?;
        if receipt.devices.len()!=identity.devices.len() || !receipt.devices.iter().zip(&identity.devices).all(|(d,id)|pci_id(&d.pci)==Some(*id))
            || validate_placement_estimate(&receipt,&plan,names).is_none() {
            return Err("invalid placement metadata receipt".into());
        }
        Ok(candidates.iter().cloned().zip(receipt.rows.into_iter().map(|r|r.memory)).collect())
    }

    async fn cache_metadata_batches(launch:&Launch,candidates:&[AdaptiveCandidate],identity:&Identity,names:&[String],
        cache:&MetadataCache,report:&AttemptHandle,cancelled:&impl Fn()->bool)->Result<(),String> {
        let missing:Vec<_>={
            let cached=cache.lock().map_err(|_|"metadata cache lock failed")?;
            candidates.iter().filter(|c|!cached.contains_key(*c)).cloned().collect()
        };
        for chunk in missing.chunks(16) {
            check_cancelled(cancelled)?;
            match estimate_batch(launch,chunk,identity,names,report,cancelled).await {
                Ok(rows)=>cache.lock().map_err(|_|"metadata cache lock failed")?.extend(rows),
                Err(err)=>{
                    check_cancelled(cancelled)?;
                    if err.contains("did not exit"){return Err(err);}
                    report.record_trial(&json!({"status":"batched_metadata_unavailable","candidates":chunk,"reason":err}))?;
                }
            }
        }
        Ok(())
    }

    async fn estimate_candidate(launch:&Launch,c:&AdaptiveCandidate,identity:&Identity,names:&[String],
        cache:&MetadataCache,report:&AttemptHandle,cancelled:&impl Fn()->bool)->Result<Vec<ContextMemoryRow>,String> {
        if let Some(rows)=cache.lock().map_err(|_|"metadata cache lock failed")?.get(c).cloned(){return Ok(rows);}
        let mut rows=estimate_batch(launch,std::slice::from_ref(c),identity,names,report,cancelled).await?;
        let (_,memory)=rows.pop().ok_or("empty placement metadata receipt")?;
        cache.lock().map_err(|_|"metadata cache lock failed")?.insert(c.clone(),memory.clone());
        Ok(memory)
    }

    // Local to this calibration. Never serialize a short screen as a Rate or
    // publish it to the performance cache. GPU bytes are in validated PCI order.
    #[derive(Clone, Debug)]
    struct ScreenedCandidate {
        candidate: AdaptiveCandidate,
        pipeline: bool,
        draft_pipeline: Option<bool>,
        batch: [u32; 2],
        shape: [u32; 2],
        prefill_seconds: f64,
        decode_seconds: f64,
        gpu_bytes: Vec<u64>,
        host_bytes: u64,
    }

    impl ScreenedCandidate {
        fn from_row(candidate:AdaptiveCandidate,r:&ContextScreen,shape:[u32;2])->Option<Self> {
            if r.status!="screened" {return None;}
            Some(Self{candidate,pipeline:r.pipeline?,draft_pipeline:r.draft_pipeline,
                batch:[r.effective_batch?,r.effective_ubatch?],shape,prefill_seconds:r.prefill_seconds?,decode_seconds:r.decode_seconds?,
                gpu_bytes:r.allocation.as_ref()?.iter().map(RetainedAllocation::lower_bound).collect::<Option<_>>()?,host_bytes:r.host_allocation?})
        }

        fn fits(&self,free:&[u64],host:Option<u64>)->bool {
            self.gpu_bytes.len()==free.len() && self.gpu_bytes.iter().zip(free).all(|(need,have)|*need<=have.saturating_add(1048576))
                && host.is_some_and(|have|self.host_bytes<=have)
        }

        fn same_class(&self,other:&Self)->bool {
            self.candidate.mmap==other.candidate.mmap && self.pipeline==other.pipeline && self.draft_pipeline==other.draft_pipeline
                && self.batch==other.batch && self.shape==other.shape
        }

        fn dominates_screen(&self,other:&Self)->bool {
            self.same_class(other) && self.candidate.context>=other.candidate.context
                && self.prefill_seconds<=other.prefill_seconds && self.decode_seconds<=other.decode_seconds
                && (self.candidate.context>other.candidate.context || self.prefill_seconds<other.prefill_seconds || self.decode_seconds<other.decode_seconds)
        }

        fn matches_rate(&self,r:&Rate)->bool {
            matches_candidate(r,&self.candidate) && r.pipeline_parallelism==Some(self.pipeline)
        }
    }

    include!("placement_management/interactive_receipt.rs");

    #[derive(Default,Debug)]
    struct DiscoveryOutcome {
        measurements:Vec<(AdaptiveCandidate,Rate)>,
        // Complete, timed-out, and malformed comparisons aren't rerun on a
        // private server just because the resident worker has since exited.
        compared:HashSet<AdaptiveCandidate>,
        required:HashSet<AdaptiveCandidate>,
        finalists:Vec<ScreenedCandidate>,
        // Feasible smaller steps from the same retained batch. Recovery need
        // not reload weights or open a new split if the boundary doesn't fit.
        standby:Vec<ScreenedCandidate>,
        // Exact native model bytes, independent of the context estimate.
        // Extra rows may be batched for other cuts at this same residency depth.
        assigned_weights:HashMap<Vec<u32>,Vec<u64>>,
        capacity_challengers:Vec<(Vec<u32>,u32)>,
        // Only populated for an explicitly requested Recommended floor.
        minimum_plan:HashMap<Vec<u32>,MinimumCutMemory>,
        minimum_payload_rejected:bool,
        minimum_attempts:MinimumProbeHistory,
        depth_payload:Option<DepthPayloadProof>,
        weight_rejected:bool,
        unresolved:bool,
        rejected:bool,
    }

    // Invocation-local exact window evidence. A completed screen/measurement
    // is retained by the common frontier; an unquantified OOM is not a bound
    // for another geometry. A retry needs a newly covered requirement.
    #[derive(Clone,Debug)]
    struct MinimumProbeEvidence {
        rejected:bool,
        unresolved:bool,
        retry:Option<MinimumRetryNeed>,
    }
    #[derive(Clone,Debug)]
    struct MinimumRetryNeed {
        gpu:Vec<u64>,
        host:Option<u64>,
        measured:bool,
    }
    type MinimumProbeHistory=HashMap<AdaptiveCandidate,MinimumProbeEvidence>;
    impl MinimumRetryNeed {
        fn fits(&self,free:&[u64],host:Option<u64>)->bool{
            self.gpu.len()==free.len() && self.gpu.iter().zip(free).all(|(need,have)|need<=have)
                && self.host.is_none_or(|need|host.is_some_and(|have|need<=have))
        }
        fn after_failure(self,free:&[u64],host:Option<u64>)->Option<Self>{
            (self.gpu.len()==free.len() && !self.fits(free,host)).then_some(self)
        }
    }
    fn minimum_cut_has_work(split:&[u32],free:&[u64],host:Option<u64>,history:&MinimumProbeHistory)->bool{
        let mut tested=false;
        for (_,e) in history.iter().filter(|(c,_)|c.split==split) {
            tested=true;
            if e.retry.as_ref().is_some_and(|n|n.fits(free,host)){return true;}
        }
        !tested
    }
    fn minimum_cut_can_reopen(split:&[u32],free:&[u64],host:Option<u64>,plans:&HashMap<Vec<u32>,MinimumCutMemory>,
        weights:&HashMap<Vec<u32>,Vec<u64>>,history:&MinimumProbeHistory)->bool{
        !plans.get(split).is_some_and(|p|p.excludes(free))
            && !weights.get(split).is_some_and(|w|weights_exceed_physical(w,free))
            && minimum_cut_has_work(split,free,host,history)
    }
    fn minimum_depth_has_work(depth:u32,free:&[u64],host:Option<u64>,plans:&HashMap<Vec<u32>,MinimumCutMemory>,
        weights:&HashMap<Vec<u32>,Vec<u64>>,history:&MinimumProbeHistory)->bool{
        let can=|s:&[u32]|minimum_cut_can_reopen(s,free,host,plans,weights,history);
        match free.len(){
            1=>can(&[depth]),
            2=>(0..=depth).any(|i|can(&[i,depth-i])),
            _=>plans.iter().filter(|(s,_)|s.iter().sum::<u32>()==depth).any(|(s,_)|can(s))
                || !history.keys().any(|c|c.split.iter().sum::<u32>()==depth),
        }
    }
    fn minimum_retry_hint(c:&AdaptiveCandidate,cache:&MetadataCache,names:&[String],free:&[u64],host:Option<u64>)->Option<MinimumRetryNeed>{
        let cached=cache.lock().ok()?;
        let p=MinimumCutMemory::from_rows(cached.get(c)?,names,false)?;
        // Raw graph estimate is ONLY a reason to retry after a real failure
        // if it was not covered then and is covered now. Never an admission
        // bound or an invented reserve.
        MinimumRetryNeed{gpu:p.estimated_gpu,host:Some(p.estimated_host),measured:false}.after_failure(free,host)
    }

    // A floor-aware placement plan is derived at the actual aligned minimum,
    // not by extrapolating a tiny reference or clamping a zero capacity hint.
    // A graph/compute estimate orders discovery only. The optional fixed
    // payload is exact native model + context tensor-buffer sizing for a
    // separately qualified allocator geometry, not a graph estimate.
    #[derive(Clone,Debug)]
    struct MinimumCutMemory {
        weights:Vec<u64>,
        fixed:Option<Vec<u64>>,
        estimated_gpu:Vec<u64>,
        estimated_host:u64,
    }
    impl MinimumCutMemory {
        fn from_rows(rows:&[ContextMemoryRow],names:&[String],fixed_proven:bool)->Option<Self>{
            let weights=assigned_gpu_weights(rows,names)?;
            let gpu=names.iter().map(|n|rows.iter().find(|r|&r.name==n)).collect::<Option<Vec<_>>>()?;
            let payload=gpu.iter().map(|r|r.model.checked_add(r.context)).collect::<Option<Vec<_>>>()?;
            let estimated_gpu=gpu.iter().zip(&payload).map(|(r,&n)|n.checked_add(r.compute)).collect::<Option<Vec<_>>>()?;
            let host=rows.iter().find(|r|r.name=="Host")?;
            Some(Self{weights,fixed:fixed_proven.then_some(payload),estimated_gpu,
                estimated_host:host.resident_total_bytes()?})
        }
        fn excludes(&self,free:&[u64])->bool{
            weights_exceed_physical(&self.weights,free) || self.fixed.as_ref().is_some_and(|n|weights_exceed_physical(n,free))
        }
        fn order_key(&self,free:&[u64],host:Option<u64>)->(u64,u64){
            // No 512 MiB estimate allowance in this planning order. Actual
            // resource admission continues to use native allocation receipts.
            let deficit=self.estimated_gpu.iter().zip(free).fold(0u64,|a,(&n,&f)|a.saturating_add(n.saturating_sub(f)))
                .saturating_add(host.map_or(0,|h|self.estimated_host.saturating_sub(h)));
            let pressure=self.estimated_gpu.iter().zip(free).map(|(&n,&f)|
                (u128::from(n)*1_000_000/u128::from(f.max(1))).min(u128::from(u64::MAX)) as u64).max().unwrap_or(u64::MAX);
            (deficit,pressure)
        }
    }

    // The installed Qwen4/Flash Next allocator's no_alloc path computes
    // tensor-buffer bytes with ggml_backend_alloc_ctx_tensors_from_buft_size,
    // the same sizing used by the real allocator (llama_model::memory_breakdown
    // and llama_memory_bufs::memory_breakdown). Its fixed KV/indexer tensors
    // grow monotonically with aligned context; recurrent tensors are fixed.
    // This is qualified for ordinary text, explicit pipeline OFF, load-mode
    // none. Other geometries still get floor-aware ordering, but must not be
    // rejected on metadata context/compute estimates. No new launch restriction.
    fn fixed_floor_payload_supported(launch:&Launch,reference:&AdaptiveCandidate)->bool{
        reference.mmap=="none" && reference.pipeline==Some(false)
            && eligible(&launch.args,has_environment_override()).is_some_and(|e|!e.mtp && !e.draft
                && !e.private_args.iter().any(|a|canonical_flag(a)=="--mmproj"))
            && gguf_architecture(&launch.args).as_deref()==Some("qwen4exp")
            && read_json::<Value>(&launch.cwd.join("context-calibration.json")).is_some_and(|m|m["qwen4LayerPayloadBounds"]==true)
    }

    async fn minimum_cut_plan(launch:&Launch,reference:&AdaptiveCandidate,minimum:u32,identity:&Identity,names:&[String],
        cache:&MetadataCache,report:&AttemptHandle,cancelled:&impl Fn()->bool)->Result<HashMap<Vec<u32>,MinimumCutMemory>,String>{
        // The schema-3 metadata worker accepts contexts >=1024. A smaller
        // user floor retains the existing actual allocation path.
        if minimum<1024{return Ok(HashMap::new());}
        let depth=reference.split.iter().sum::<u32>();
        let splits=match reference.split.len(){
            1=>vec![vec![depth]],
            2=>(0..=depth).map(|n|vec![n,depth-n]).collect(),
            _=>std::iter::once(reference.split.clone()).chain(split_neighbors(&reference.split)).collect(),
        };
        let candidates=splits.into_iter().map(|split|AdaptiveCandidate{context:minimum,split,..reference.clone()}).collect::<Vec<_>>();
        cache_metadata_batches(launch,&candidates,identity,names,cache,report,cancelled).await?;
        let fixed_proven=fixed_floor_payload_supported(launch,reference);
        let rows={
            let cached=cache.lock().map_err(|_|"metadata cache lock failed")?;
            candidates.iter().filter_map(|c|Some((c.split.clone(),MinimumCutMemory::from_rows(cached.get(c)?,names,fixed_proven)?))).collect::<HashMap<_,_>>()
        };
        let free=physical_free(&identity.devices).await?;
        let host=host_available_bytes();
        let mut ordered=rows.iter().collect::<Vec<_>>();
        ordered.sort_by_key(|(s,r)|(r.excludes(&free),r.order_key(&free,host),(*s).clone()));
        report.record_trial(&json!({"status":"minimum_context_placement_plan","gpuLayers":depth,"minimumContext":minimum,
            "cuts":candidates.len(),"validatedCuts":rows.len(),"fixedPayloadProof":fixed_proven,"physicalFree":free,"hostAvailable":host,
            "placements":ordered.iter().map(|(s,r)|json!({"split":s,"modelBytes":r.weights,"fixedGpuBytes":r.fixed,
                "estimatedGpuBytes":r.estimated_gpu,"estimatedHostBytes":r.estimated_host,"excludedByFixedPayload":r.excludes(&free)})).collect::<Vec<_>>(),
            "reason":"Plan fixed requested context before weight loads; only exact mandatory buffer evidence excludes a cut, compute estimates order discovery"}))?;
        Ok(rows)
    }

    fn minimum_depth_exhausted(depth:u32,free:&[u64],plan:&HashMap<Vec<u32>,MinimumCutMemory>)->bool{
        let excluded=|split:&[u32]|plan.get(split).is_some_and(|p|p.excludes(free));
        match free.len(){1=>excluded(&[depth]),2=>(0..=depth).all(|i|excluded(&[i,depth-i])),_=>false}
    }

    // Use two metadata points to scale total context-dependent memory,
    // including the compute graph. Observed metadata error from a prior
    // validated window is an estimate correction, not an admission reserve.
    type ContextEstimateCorrection = std::sync::Mutex<Vec<i128>>;

    // User-authorized 512 MiB fluctuation allowance, exclusively for the
    // mathematical Recommended Context center. Never pass it to admission,
    // worker allocation budgets, historical cache validation or Custom context.
    const CONTEXT_ESTIMATION_BUFFER_BYTES:u64=512*1024*1024;
    fn context_estimation_budget(free:&[u64])->Vec<u64> {
        free.iter().map(|&bytes|bytes.saturating_sub(CONTEXT_ESTIMATION_BUFFER_BYTES)).collect()
    }

    fn assigned_gpu_weights(rows:&[ContextMemoryRow],names:&[String])->Option<Vec<u64>> {
        names.iter().map(|n|rows.iter().find(|r|&r.name==n).map(|r|r.model)).collect()
    }

    // Native proof contains only target tensors that must occupy a GPU
    // when their physical layer is assigned there. Minimize each layer
    // across the selected devices, then sum the offloaded suffix (including
    // output). No graph, cache, external draft or projector estimates enter
    // this bound, so a fitting bound never admits an allocation by itself.
    #[derive(Clone,Debug,PartialEq,Eq)]
    struct DepthPayloadProof {
        suffix_bytes:Vec<u64>,
        devices:usize,
    }
    impl DepthPayloadProof {
        fn from_layers(payloads:&[Vec<u64>],full:u32,devices:usize)->Option<Self> {
            if full==0 || devices==0 || payloads.len()!=devices
                || payloads.iter().any(|v|v.len()!=full as usize){return None;}
            let mut suffix_bytes=vec![0u64];
            for index in (0..full as usize).rev(){
                let n=payloads.iter().map(|v|v[index]).min()?;
                suffix_bytes.push(suffix_bytes.last()?.checked_add(n)?);
            }
            Some(Self{suffix_bytes,devices})
        }
        fn required(&self,depth:u32)->Option<u64>{self.suffix_bytes.get(depth as usize).copied()}
        fn excludes(&self,depth:u32,free:&[u64])->bool {
            free.len()==self.devices && self.required(depth).is_some_and(|n|
                u128::from(n)>free.iter().map(|&n|u128::from(n)).sum::<u128>())
        }
    }

    #[derive(Deserialize)]
    #[serde(rename_all="camelCase",deny_unknown_fields)]
    struct NativeLayerPayloadResult {
        schema:u32,
        architecture:String,
        full_layers:u32,
        devices:Vec<PlacementEstimateDevice>,
        layer_payload_bytes:Vec<Vec<u64>>,
        weight_loads:u32,
        seconds:f64,
    }

    async fn native_depth_payload(launch:&Launch,reference:&AdaptiveCandidate,identity:&Identity,names:&[String],
        report:&AttemptHandle,cancelled:&impl Fn()->bool)->Result<Option<DepthPayloadProof>,String> {
        // The additive capability is trusted only in the already hash-validated
        // runtime. Unsupported architectures/runtimes retain ordinary discovery.
        if !read_json::<Value>(&launch.cwd.join("context-calibration.json")).is_some_and(|m|m["qwen4LayerPayloadBounds"]==true)
            || gguf_architecture(&launch.args).as_deref()!=Some("qwen4exp"){return Ok(None);}
        let full=identity.baseline.iter().sum::<u32>();
        let trial=candidate_launch(launch,reference);
        let plan=placement_estimate_plan(&trial,std::slice::from_ref(&reference.split),names)
            .ok_or("native payload request cannot represent requested geometry")?;
        let request=json!({"schema":6,"args":plan.args,"weightBounds":{"fullLayers":full}});
        let result:Result<NativeLayerPayloadResult,String>=run_context_worker_locked(&trial,&request,report,cancelled).await;
        let result=match result{
            Ok(r)=>r,
            Err(err)=>{
                check_cancelled(cancelled)?;
                if err.contains("did not exit"){return Err(err);}
                report.record_trial(&json!({"status":"depth_payload_unavailable","reason":err}))?;
                return Ok(None);
            }
        };
        let valid=result.schema==6 && result.weight_loads==0 && result.full_layers==full
            && result.architecture=="qwen4exp" && native_architecture_matches_gguf(&trial.args,&result.architecture)
            && result.seconds.is_finite() && result.seconds>0.
            && result.devices.len()==identity.devices.len() && names.len()==identity.devices.len()
            && result.devices.iter().zip(&identity.devices).zip(names).all(|((d,id),name)|&d.name==name && pci_id(&d.pci)==Some(*id));
        let proof=valid.then(||DepthPayloadProof::from_layers(&result.layer_payload_bytes,full,names.len())).flatten();
        if let Some(p)=&proof{
            report.record_trial(&json!({"status":"depth_payload_proof","fullLayers":full,"pciDevices":identity.devices,
                "layerPayloadBytes":result.layer_payload_bytes,"suffixLowerBoundBytes":p.suffix_bytes,"weightLoads":result.weight_loads,
                "seconds":result.seconds,"reason":"Minimum unique native GPU tensor payload per physical layer across selected devices, summed over the offloaded suffix; excludes cache and graph allocations"}))?;
        }else{
            report.record_trial(&json!({"status":"depth_payload_unavailable","reason":"Invalid native payload receipt"}))?;
        }
        Ok(proof)
    }

    fn weights_exceed_physical(weights:&[u64],free:&[u64])->bool {
        weights.len()==free.len() && weights.iter().zip(free).any(|(need,have)|need>have)
    }

    // In a one/two-device Layer split the finite cuts at one depth are
    // exactly [depth] or [0,depth] ... [depth,0]. Each must have its own
    // validated weight receipt; never infer another cut from a total or
    // from a buffered context estimate. Recheck against CURRENT physical
    // resources. More devices retain the existing neighbor frontier.
    fn depth_weights_exhausted(depth:u32,free:&[u64],bounds:&HashMap<Vec<u32>,Vec<u64>>)->bool {
        let rejected=|split:&[u32]| bounds.get(split).is_some_and(|w|weights_exceed_physical(w,free));
        match free.len() {
            1=>rejected(&[depth]),
            2=>(0..=depth).all(|i|rejected(&[i,depth-i])),
            _=>false,
        }
    }

    fn allocation_budget_reopened(lower:&[u64],before:&[u64],after:&[u64])->bool {
        lower.len()==before.len() && lower.len()==after.len()
            && lower.iter().zip(before).any(|(need,have)|need>have)
            && lower.iter().zip(after).all(|(need,have)|need<=have)
    }

    fn context_ordering_hint(reference:u32, rows:&[ContextMemoryRow], second:u32, other:&[ContextMemoryRow],
        names:&[String], free:&[u64], host:Option<u64>, correction:&[i128], maximum:u32, slots:u32)->Option<u32> {
        if names.len()!=free.len() || reference==second || reference==0 || second==0{return None;}
        let total=|r:&ContextMemoryRow|r.resident_total_bytes().map(i128::from);
        let mut limit=i128::from(maximum);
        let dn=i128::from(second)-i128::from(reference);
        for (i,(name,budget)) in names.iter().map(String::as_str).zip(free.iter().copied())
            .chain(host.map(|bytes|("Host",bytes))).enumerate() {
            let first=total(rows.iter().find(|r|r.name==name)?)?;
            let later=total(other.iter().find(|r|r.name==name)?)?;
            let dm=later-first;
            let error=correction.get(i).copied().unwrap_or(0);
            let room=i128::from(budget)-first-error;
            if dm*dn>0 {
                // Floor the estimate before alignment, including when the
                // current reference itself exceeds the measured budget.
                let numerator=room*dn;
                let delta=if dm>0 {numerator.div_euclid(dm)}else{(-numerator).div_euclid(-dm)};
                limit=limit.min(i128::from(reference)+delta);
            } else if room<0 {
                return Some(0);
            }
        }
        let align=slots.checked_mul(256).filter(|a|*a!=0)?;
        Some((limit.max(0).min(i128::from(maximum)) as u32)/align*align)
    }

    // 5,000 tokens, rounded to the nearest representable native alignment.
    // Clamp at the model ceiling and the minimum complete workload. Never
    // replace a rejected window member with a new boundary-refinement probe.
    fn recommended_context_window(center:u32, maximum:u32, slots:u32, requested_minimum:u32)->Option<Vec<u32>> {
        let alignment=slots.checked_mul(256).filter(|&n|n>0)?;
        let minimum=recommended_context_floor(slots,requested_minimum)?;
        let maximum=maximum/alignment*alignment;
        if maximum<minimum || (requested_minimum==0 && center<minimum){return None;}
        // The user's explicit floor is an actual allocation candidate even when
        // the estimated center is lower. An estimate alone cannot veto it.
        let center=(center/alignment*alignment).clamp(minimum,maximum);
        let delta=((5000u64+u64::from(alignment)/2)/u64::from(alignment)).max(1)
            .checked_mul(u64::from(alignment))?.min(u64::from(u32::MAX)) as u32;
        let mut contexts=vec![center];
        for context in [center.saturating_sub(delta).max(minimum),center.saturating_add(delta).min(maximum)] {
            if !contexts.contains(&context){contexts.push(context);}
        }
        Some(contexts)
    }

    #[cfg(test)]
    #[test]
    fn recommended_window_tests_center_then_lower_then_upper_only() {
        assert_eq!(recommended_context_window(143360,1048576,1,0),Some(vec![143360,138240,148480]));
        assert_eq!(recommended_context_window(179456,1048576,1,0),Some(vec![179456,174336,184576]));
        assert_eq!(recommended_context_window(65536,65536,1,0),Some(vec![65536,60416]));
        assert_eq!(recommended_context_window(0,262144,1,0),None);
        assert_eq!(recommended_context_window(143360,1048576,4,0),Some(vec![143360,138240,148480]));
        assert_eq!(recommended_context_window(0,256,1,0),None);
    }

    #[cfg(test)]
    #[test]
    fn recommended_minimum_clamps_only_upward_and_preserves_unset() {
        assert_eq!(recommended_context_window(2048,131072,1,32768),Some(vec![32768,37888]));
        assert_eq!(recommended_context_window(35072,131072,1,32769),Some(vec![35072,33024,40192]));
        assert_eq!(recommended_context_window(0,131072,1,32768),Some(vec![32768,37888]));
        assert_eq!(recommended_context_window(65536,65536,1,65536),Some(vec![65536]));
        assert_eq!(recommended_context_window(2048,8192,1,8193),None);
        assert_eq!(recommended_context_window(2048,131072,1,0),Some(vec![2048,512,7168]));
        assert_eq!(recommended_context_floor(4,32769),Some(33792));
        assert_eq!(recommended_context_floor(1,u32::MAX),None);
        let seeds=[crate::model_profiles::PlacementSeed{context:2048,tensor_split:vec![0.6,0.4],mmap:false},
            crate::model_profiles::PlacementSeed{context:65536,tensor_split:vec![0.6,0.4],mmap:false}];
        assert_eq!(adaptive_contexts(4096,true,131072,1,&seeds,32768),vec![131072,65536,32768]);
        assert!(adaptive_contexts(4096,true,8192,1,&seeds,8193).is_empty());
        assert_eq!(adaptive_contexts(4096,false,131072,1,&seeds,32768),vec![4096]);
    }

    #[cfg(test)]
    #[test]
    fn context_estimate_includes_growing_compute_and_observed_metadata_error() {
        let row=|context,compute|ContextMemoryRow{name:"CUDA0".into(),model:1000,context,compute,file_backed_lookup_bytes:None,file_backed_model_bytes:None};
        let first=[row(1000,500)];
        let second=[row(1050,600)];
        let names=["CUDA0".into()];
        assert_eq!(context_ordering_hint(100000,&first,105000,&second,&names,&[2600],None,&[50],262144,1),Some(101632));
        assert_eq!(context_ordering_hint(100000,&first,105000,&second,&names,&[1000],None,&[50],262144,1),Some(48128));
    }

    #[cfg(test)]
    #[test]
    fn context_estimation_buffer_is_per_gpu_and_only_for_center() {
        let mib=1024*1024u64;
        let free=[14190*mib,9889*mib];
        let budget=context_estimation_budget(&free);
        assert_eq!(budget,vec![13678*mib,9377*mib]);
        assert_eq!(context_estimation_budget(&[256*mib,512*mib]),vec![0,0]);
        let row=|name:&str,model,context,compute|ContextMemoryRow{name:name.into(),model,context,compute,file_backed_lookup_bytes:None,file_backed_model_bytes:None};
        let names=["CUDA0".into(),"CUDA1".into()];
        let first=[row("CUDA0",10278*mib,2394*mib,1721*mib),row("CUDA1",6241*mib,1075*mib,568*mib)];
        let second=[row("CUDA0",10278*mib,2517*mib,1746*mib),row("CUDA1",6241*mib,1130*mib,593*mib)];
        let raw=context_ordering_hint(99840,&first,104960,&second,&names,&free,None,&[],262144,1).unwrap();
        let buffered=context_ordering_hint(99840,&first,104960,&second,&names,&budget,None,&[],262144,1).unwrap();
        assert!(buffered<raw);
        assert_eq!(free,[14190*mib,9889*mib]);
        assert!(recommended_context_window(buffered,262144,1,0).unwrap().len()==3);
    }

    #[cfg(test)]
    #[test]
    fn allocation_recheck_requires_measured_deficit_to_be_resolved() {
        let lower=[15091663872,8266500224];
        let before=[14879293440,10369368064];
        let after=[15415115776,10375659520];
        assert!(allocation_budget_reopened(&lower,&before,&after));
        assert!(!allocation_budget_reopened(&lower,&before,&before));
        assert!(!allocation_budget_reopened(&lower,&after,&after));
        assert!(!allocation_budget_reopened(&lower,&before,&[after[0],lower[1]-1]));
        assert!(!allocation_budget_reopened(&lower,&before,&[after[0]]));
    }

    // If the reference cut's exact assigned weights already exceed the
    // combined physical budget, investigate the remaining two-device cuts
    // together rather than spawning a graph worker per neighbor. This is
    // metadata only, using the same validated receipts/cache; no assumption
    // that weight totals are invariant across splits or devices. A failed
    // batch is not capacity evidence and ordinary on-demand discovery remains.
    async fn batch_weight_cuts(launch:&Launch,reference:&AdaptiveCandidate,identity:&Identity,names:&[String],
        cache:&MetadataCache,report:&AttemptHandle,cancelled:&impl Fn()->bool)->Result<HashMap<Vec<u32>,Vec<u64>>,String> {
        let depth=reference.split.iter().sum::<u32>();
        if reference.split.len()!=2 {return Ok(HashMap::new());}
        let candidates:Vec<_>=(0..=depth).map(|i|{let mut c=reference.clone();c.split=vec![i,depth-i];c}).collect();
        cache_metadata_batches(launch,&candidates,identity,names,cache,report,cancelled).await?;
        let cached=cache.lock().map_err(|_|"metadata cache lock failed")?;
        let bounds=candidates.iter().filter_map(|c|Some((c.split.clone(),assigned_gpu_weights(cached.get(c)?,names)?))).collect::<HashMap<_,_>>();
        report.record_trial(&json!({"status":"weight_cut_metadata","gpuLayers":depth,"referenceContext":reference.context,
            "cuts":candidates.len(),"validatedCuts":bounds.len(),"pciDevices":identity.devices,
            "reason":"Batch exact assigned model bytes after aggregate weight deficit; each cut independently validated"}))?;
        Ok(bounds)
    }

    async fn capacity_challengers(launch:&Launch,reference:&AdaptiveCandidate,second:u32,maximum:u32,slots:u32,requested_minimum:u32,
        identity:&Identity,names:&[String],cache:&MetadataCache,scanned:&std::sync::Mutex<HashMap<u32,(u32,u32)>>,
        correction:&[i128],report:&AttemptHandle,cancelled:&impl Fn()->bool)->Result<Vec<(Vec<u32>,u32)>,String> {
        if reference.context==second || reference.split.len()<2{return Ok(vec![]);}
        let depth=reference.split.iter().sum::<u32>();
        let (first_context,second)=if reference.split.len()==2 {
            *scanned.lock().map_err(|_|"capacity discovery lock failed")?.entry(depth).or_insert((reference.context,second))
        } else {(reference.context,second)};
        let splits=if reference.split.len()==2 {
            (0..=depth).map(|i|vec![i,depth-i]).collect::<Vec<_>>()
        } else {split_neighbors(&reference.split)};
        let candidates=splits.into_iter().map(|split|AdaptiveCandidate{context:first_context,split,..reference.clone()}).collect::<Vec<_>>();
        cache_metadata_batches(launch,&candidates,identity,names,cache,report,cancelled).await?;
        let free=physical_free(&identity.devices).await?;
        let host=host_available_bytes();
        let fixed_floor=if requested_minimum>0 {recommended_context_floor(slots,requested_minimum)}else{None};
        let fixed_proven=fixed_floor.is_some_and(|n|n>=1024) && fixed_floor_payload_supported(launch,reference);
        let eligible={
            let rows=cache.lock().map_err(|_|"metadata cache lock failed")?;
            candidates.iter().filter(|c|rows.get(*c).is_some_and(|r|
                assigned_gpu_weights(r,names).is_some_and(|w|!weights_exceed_physical(&w,&free))
                && r.iter().find(|v|v.name=="Host").is_none_or(|v|host.zip(v.resident_model_bytes()).is_some_and(|(h,m)|m<=h))
                && (!fixed_proven || fixed_floor.and_then(|n|rows.get(&AdaptiveCandidate{context:n,..(*c).clone()}))
                    .and_then(|r|MinimumCutMemory::from_rows(r,names,true)).is_none_or(|p|!p.excludes(&free)))))
                .map(|c|AdaptiveCandidate{context:second,..c.clone()}).collect::<Vec<_>>()
        };
        cache_metadata_batches(launch,&eligible,identity,names,cache,report,cancelled).await?;
        let free=physical_free(&identity.devices).await?;
        let host=host_available_bytes();
        let budget=context_estimation_budget(&free);
        let rows=cache.lock().map_err(|_|"metadata cache lock failed")?;
        let mut hints=Vec::new();
        for c in &eligible {
            let a=AdaptiveCandidate{context:first_context,..c.clone()};
            let (Some(first),Some(later))=(rows.get(&a),rows.get(c)) else{continue;};
            if let Some(center)=context_ordering_hint(a.context,first,c.context,later,names,&budget,host,correction,maximum,slots) {
                if requested_minimum>0 && recommended_context_floor(slots,requested_minimum).is_some_and(|floor|center<floor) {
                    // This is a poor estimate, not a larger-capacity challenger.
                    // The floor-aware frontier can still test the exact floor.
                    continue;
                }
                if let Some(window)=recommended_context_window(center,maximum,slots,requested_minimum){
                    if let Some(upper)=window.into_iter().max(){hints.push((c.split.clone(),upper));}
                }
            }
        }
        hints.sort_by(|a,b|b.1.cmp(&a.1).then_with(||a.0.cmp(&b.0)));
        report.record_trial(&json!({"status":"context_capacity_discovery","gpuLayers":depth,
            "scope":if reference.split.len()==2{"all two-device cuts"}else{"adjacent layer transfers"},
            "reference":first_context,"secondReference":second,"cuts":candidates.len(),
            "weightFeasibleCuts":eligible.len(),"validatedContextHints":hints,"physicalFree":free,
            "reason":"Metadata orders additional context-capacity challengers; only actual verified allocations and complete samples can win"}))?;
        Ok(hints)
    }

    // A retained worker request uses one fixed split and load mode. Auto and
    // explicit pipeline candidates share weights and the invocation proof set.
    async fn schedule_candidates(launch:&Launch,candidates:Vec<AdaptiveCandidate>,identity:&Identity,names:&[String],
        cache:&MetadataCache,payload_cache:&OnceLock<Option<DepthPayloadProof>>,capacity_scanned:&std::sync::Mutex<HashMap<u32,(u32,u32)>>,correction:&ContextEstimateCorrection,workload:[u32;2],historical:&HashSet<AdaptiveCandidate>,recommended:bool,requested_minimum:u32,initial_placement:bool,
        incumbent:Option<f64>,minimum_history:&MinimumProbeHistory,rejected:&[AdaptiveCandidate],contention:&impl Fn()->ContentionSnapshot,report:&AttemptHandle,cancelled:&impl Fn()->bool)->Result<DiscoveryOutcome,String> {
        let marker:Option<Value>=read_json(&launch.cwd.join("context-calibration.json"));
        if !read_json::<Capability>(&launch.cwd.join("context-calibration.json")).is_some_and(|m|retained_proof_capability(&m)) {
            return Err("Adaptive placement requires the retained interactive-comparison runtime; refusing to benchmark unproven candidates".into());
        }
        let mtp_supported=marker.as_ref().is_some_and(|m|m["embeddedMtpRetainedWeights"]==true);
        let external_mtp_supported=marker.as_ref().is_some_and(|m|m["externalMtpRetainedWeights"]==true);
        let mut groups:Vec<Vec<AdaptiveCandidate>>=vec![];
        for c in candidates {
            if let Some(group)=groups.iter_mut().find(|g|g[0].split==c.split && g[0].mmap==c.mmap) {
                if !group.contains(&c){group.push(c);}
            }else{groups.push(vec![c]);}
        }
        let mut outcome=DiscoveryOutcome::default();
        for group in groups {
            check_cancelled(cancelled)?;
            let trial=candidate_launch(launch,&group[0]);
            let Some(e)=eligible(&trial.args,has_environment_override()) else{return Err("Unsupported retained probe launch geometry".into());};
            if (e.draft && !e.mtp) || (e.mtp && if e.draft {!external_mtp_supported} else {!mtp_supported}) {return Err("Runtime cannot verify retained speculative geometry".into());}
            let arg=|flag:&str|e.private_args.windows(2).find(|p|canonical_flag(&p[0])==flag).map(|p|p[1].clone());
            let (Some(k),Some(v))=(arg("--cache-type-k"),arg("--cache-type-v")) else{return Err("Missing retained probe KV precision".into());};
            let unified=e.private_args.iter().any(|a|a=="--kv-unified");
            let slots=if unified{1}else{arg("--parallel").and_then(|v|v.parse::<u32>().ok()).unwrap_or(0)};
            if slots==0{return Err("Invalid retained probe slot geometry".into());}
            let mut pending=group.clone();
            let mut proven=Vec::<ScreenedCandidate>::new();
            // Anchor the first split to its healthy placement, but calculate
            // its center against the same live buffered budget as later splits.
            // Never start from the native maximum's enormous compute graph.
            let maximum=group.iter().map(|c|c.context).max().unwrap_or(0);
            let healthy=group.iter().find(|c|historical.contains(*c)).map(|c|c.context);
            let initial_center=if initial_placement {healthy}else{None};
            let mut reference_candidate=group[0].clone();
            if recommended {
                let requested=eligible(&launch.args,has_environment_override()).ok_or("invalid reference launch geometry")?.context;
                let align=slots.checked_mul(256).ok_or("context alignment overflow")?;
                reference_candidate.context=healthy.unwrap_or(requested).min(maximum)/align*align;
                // The native metadata protocol requires at least 1024 tokens.
                let minimum=1024u32.div_ceil(align)*align;
                reference_candidate.context=reference_candidate.context.max(minimum).min(maximum);
                if requested_minimum>0 {
                    reference_candidate.context=recommended_context_floor(slots,requested_minimum)
                        .ok_or("minimum context overflow")?.max(minimum).min(maximum);
                }
            }
            let reference=reference_candidate.context;
            let metadata_rows=match estimate_candidate(launch,&reference_candidate,identity,names,cache,report,cancelled).await {
                Ok(rows)=>rows,
                Err(err)=>{
                    check_cancelled(cancelled)?;
                    if err.contains("did not exit"){return Err(err);}
                    report.record_trial(&json!({"status":"retained_probe_unresolved","candidate":reference_candidate,
                        "reason":err}))?;
                    outcome.unresolved=true;
                    continue;
                }
            };
            let metadata=Some(&metadata_rows);
            let Some(weights)=assigned_gpu_weights(&metadata_rows,names) else{
                report.record_trial(&json!({"status":"retained_probe_unresolved","candidates":group,
                    "reason":"Exact assigned weight evidence unavailable; no sustained benchmark admitted"}))?;
                outcome.unresolved=true;
                continue;
            };
            outcome.assigned_weights.insert(reference_candidate.split.clone(),weights.clone());
            // Weight-only rejection must precede the mathematical context
            // window. A zero window is NOT proof of physical insufficiency.
            // Use unbuffered, PCI-ordered dedicated memory, exactly as the
            // existing retained-load and final-allocation guards do.
            let available=physical_free(&identity.devices).await?;
            let aligned_floor=if recommended && requested_minimum>0 {
                recommended_context_floor(slots,requested_minimum).ok_or("minimum context overflow")?
            } else {0};
            let aggregate_weight_deficit=weights.iter().map(|&n|u128::from(n)).sum::<u128>()>available.iter().map(|&n|u128::from(n)).sum::<u128>();
            if aligned_floor>=1024 && !aggregate_weight_deficit {
                outcome.minimum_plan=minimum_cut_plan(launch,&reference_candidate,aligned_floor,identity,names,cache,report,cancelled).await?;
                outcome.assigned_weights.extend(outcome.minimum_plan.iter().map(|(s,r)|(s.clone(),r.weights.clone())));
            }
            if weights_exceed_physical(&weights,&available) {
                report.record_trial(&json!({"status":"known_weight_bound","candidate":reference_candidate,
                    "requiredModelBytes":weights,"physicalFree":available,"pciDevices":identity.devices,"phase":"before_context_window"}))?;
                outcome.rejected=true;
                outcome.weight_rejected=true;
                if weights.iter().map(|&n|u128::from(n)).sum::<u128>()>available.iter().map(|&n|u128::from(n)).sum::<u128>() {
                    if payload_cache.get().is_none(){
                        let proof=native_depth_payload(launch,&reference_candidate,identity,names,report,cancelled).await?;
                        // Check the bound against this independently validated
                        // assigned model allocation before using it.
                        let depth=reference_candidate.split.iter().sum::<u32>();
                        let proof=proof.filter(|p|p.required(depth).is_some_and(|n|
                            u128::from(n)<=weights.iter().map(|&w|u128::from(w)).sum::<u128>()));
                        let _=payload_cache.set(proof);
                    }
                    outcome.depth_payload=payload_cache.get().and_then(|p|p.clone());
                    let depth=reference_candidate.split.iter().sum::<u32>();
                    // If the lower bound cannot prove this depth impossible,
                    // retain the existing exact cut-specific proof.
                    if !outcome.depth_payload.as_ref().is_some_and(|p|p.excludes(depth,&available)){
                        if aligned_floor>=1024 {
                            outcome.minimum_plan=minimum_cut_plan(launch,&reference_candidate,aligned_floor,identity,names,cache,report,cancelled).await?;
                            outcome.assigned_weights.extend(outcome.minimum_plan.iter().map(|(s,r)|(s.clone(),r.weights.clone())));
                        } else {
                            outcome.assigned_weights.extend(batch_weight_cuts(launch,&reference_candidate,identity,names,cache,report,cancelled).await?);
                        }
                    }
                }
                continue;
            }
            if aligned_floor>0 {
                let available=physical_free(&identity.devices).await?;
                if let Some(fixed)=outcome.minimum_plan.get(&reference_candidate.split).and_then(|p|p.fixed.as_ref()).filter(|n|weights_exceed_physical(n,&available)){
                    report.record_trial(&json!({"status":"minimum_context_payload_exceeds_physical_free","candidate":reference_candidate,
                        "minimumContext":aligned_floor,"requiredGpuBytesLowerBound":fixed,"physicalFree":available,"pciDevices":identity.devices,
                        "reason":"Native fixed model and context tensor buffers alone exceed current dedicated memory; no compute estimate or allowance used"}))?;
                    outcome.minimum_payload_rejected=true;
                    outcome.rejected=true;
                    continue;
                }
            }
            if recommended {
                let host=host_available_bytes();
                let mut second_reference=None;
                let mut applied_error=vec![];
                let available=physical_free(&identity.devices).await?;
                let estimation_budget=context_estimation_budget(&available);
                let calculated={
                    let mut second=reference_candidate.clone();
                    let window=recommended_context_window(reference,maximum,slots,0).ok_or("invalid metadata reference context")?;
                    second.context=window.iter().copied().find(|&n|n>reference).or_else(||window.iter().copied().find(|&n|n<reference && n>=1024)).unwrap_or(reference);
                    if second.context==reference {reference} else {
                        let other=match estimate_candidate(launch,&second,identity,names,cache,report,cancelled).await {
                            Ok(rows)=>rows,
                            Err(err)=>{
                                check_cancelled(cancelled)?;
                                if err.contains("did not exit"){return Err(err);}
                                report.record_trial(&json!({"status":"retained_probe_unresolved","candidate":second,"reason":err}))?;
                                outcome.unresolved=true;
                                continue;
                            }
                        };
                        second_reference=Some(second.context);
                        if reference_candidate.pipeline.is_some() {
                            applied_error=correction.lock().map_err(|_|"context estimate correction lock failed")?.clone();
                        }
                        context_ordering_hint(reference,&metadata_rows,second.context,&other,names,&estimation_budget,host_available_bytes(),
                            &applied_error,maximum,slots).ok_or("No mathematical context estimate")?
                    }
                };
                let mut calculated=calculated;
                let mut available=available;
                let mut estimation_budget=estimation_budget;
                let mut host=host;
                if let Some(second)=second_reference {
                    outcome.capacity_challengers.extend(capacity_challengers(launch,&reference_candidate,second,maximum,slots,requested_minimum,
                        identity,names,cache,capacity_scanned,&applied_error,report,cancelled).await?);
                    available=physical_free(&identity.devices).await?;
                    estimation_budget=context_estimation_budget(&available);
                    host=host_available_bytes();
                    let other=AdaptiveCandidate{context:second,..reference_candidate.clone()};
                    let other=estimate_candidate(launch,&other,identity,names,cache,report,cancelled).await?;
                    calculated=context_ordering_hint(reference,&metadata_rows,second,&other,names,&estimation_budget,host,
                        &applied_error,maximum,slots).ok_or("No mathematical context estimate after capacity discovery")?;
                }
                let center=initial_center.map_or(calculated,|healthy|healthy.min(calculated));
                let Some(contexts)=recommended_context_window(center,maximum,slots,requested_minimum) else {
                    report.record_trial(&json!({"status":"retained_probe_unresolved","split":group[0].split,
                        "contextHint":center,"reason":"Mathematical center does not hold the complete workload; no invented minimum-context candidate"}))?;
                    outcome.unresolved=true;
                    continue;
                };
                pending=contexts.iter().map(|&context| {
                    let mut candidate=group[0].clone();
                    candidate.context=context;
                    candidate
                }).collect();
                report.record_trial(&json!({"status":"context_fit_hint","split":group[0].split,"reference":reference,
                    "secondReference":second_reference,"historicalCenter":initial_center,"observedMetadataErrorBytes":applied_error.iter().map(|v|*v as i64).collect::<Vec<_>>(),
                    "contextHint":center,"centerContext":contexts[0],"candidates":contexts,"requestedMinimumContext":requested_minimum,
                    "offsetTokens":5000,"alignment":slots.saturating_mul(256),
                    "physicalFree":available,"estimationBudgetBytes":estimation_budget,"estimationBufferBytesPerGpu":CONTEXT_ESTIMATION_BUFFER_BYTES,"hostAvailable":host,
                    "reason":"User-authorized buffered mathematical center and one neighboring context on either side; actual admission uses unbuffered free VRAM"}))?;
            }
            if aligned_floor>0 && minimum_history.keys().any(|c|c.split==group[0].split && c.mmap==group[0].mmap && c.pipeline==group[0].pipeline) {
                let free=physical_free(&identity.devices).await?;
                let host=host_available_bytes();
                let mut retry=minimum_history.iter().filter(|(c,_)|c.split==group[0].split && c.mmap==group[0].mmap && c.pipeline==group[0].pipeline)
                    .filter_map(|(c,e)|{
                        let need=e.retry.as_ref().filter(|n|n.fits(&free,host));
                        if need.is_none(){
                            outcome.unresolved|=e.unresolved;
                            outcome.rejected|=e.rejected;
                        }
                        need.map(|n|(c.clone(),n.clone()))
                    }).collect::<Vec<_>>();
                retry.sort_by_key(|(c,_)|c.context);
                report.record_trial(&json!({"status":"minimum_context_window_revisited","split":group[0].split,"physicalFree":free,"hostAvailable":host,
                    "retries":retry.iter().map(|(c,n)|json!({"candidate":c,"requiredGpuBytes":n.gpu,"requiredHostBytes":n.host,"measured":n.measured})).collect::<Vec<_>>(),
                    "reason":"Preserve original window and completed evidence; retry only exact candidates with newly covered requirements"}))?;
                pending=retry.into_iter().map(|(c,_)|c).collect();
                if pending.is_empty(){continue;}
            }
            pending.retain(|c|!rejected.iter().any(|r|r.context==c.context && r.split==c.split && r.mmap==c.mmap
                && (c.pipeline.is_none() || r.pipeline==c.pipeline)));
            if pending.is_empty(){continue;}
            let mut probe_queue:VecDeque<Vec<AdaptiveCandidate>>=vec![pending].into();
            let mut resource_rechecked=HashSet::new();
            while let Some(mut batch)=probe_queue.pop_front() {
                check_cancelled(cancelled)?;
                let free=physical_free(&identity.devices).await?;
                let host=host_available_bytes();
                if aligned_floor>0 {
                    batch.retain(|c|minimum_history.get(c).is_none_or(|e|
                        e.retry.as_ref().is_some_and(|n|n.fits(&free,host))));
                    if batch.is_empty(){continue;}
                }
                if weights_exceed_physical(&weights,&free) {
                    outcome.weight_rejected=true;
                    for c in &batch {
                        report.record_trial(&json!({"status":"known_weight_bound","candidate":c,
                            "requiredModelBytes":weights,"physicalFree":free,"pciDevices":identity.devices,"phase":"retained_probe"}))?;
                        outcome.rejected=true;
                    }
                    continue;
                }
                // Only assigned host weight bytes, not estimated context
                // or compute, are relevant to this optional probe's load
                // guard. Unknown host geometry is not proof of failure
                // and cannot admit a sustained benchmark.
                let host_model=metadata.as_ref().and_then(|rows|rows.iter().find(|r|r.name=="Host")).and_then(ContextMemoryRow::resident_model_bytes);
                if host.zip(host_model).is_none_or(|(available,model)|model>available){
                    report.record_trial(&json!({"status":"retained_host_weight_guard","candidates":batch,
                        "residentHostModelBytes":host_model,"fileBackedModelBytes":metadata.as_ref().and_then(|rows|rows.iter().find(|r|r.name=="Host")).and_then(|r|r.file_backed_model_bytes),"fileBackedLookupBytes":metadata.as_ref().and_then(|rows|rows.iter().find(|r|r.name=="Host")).and_then(|r|r.file_backed_lookup_bytes),"hostAvailable":host}))?;
                    report.record_trial(&json!({"status":"retained_probe_unresolved","candidates":batch,
                        "reason":"Host telemetry or assigned host weight budget unavailable"}))?;
                    outcome.unresolved=true;
                    continue;
                }
                // Screen only short execution, independent of sustained
                // benchmark workload. No estimated fit filter, no minimum
                // group size; explicit single candidates are legal.
                let prompt=FIT_PROMPT;
                let mut selected=Vec::new();
                let mut request=Vec::new();
                for c in &batch {
                    if !retained_context_compatible(&e.private_args,c.context,unified,prompt){
                        report.record_trial(&json!({"status":"retained_probe_unresolved","candidate":c,
                            "reason":"Context cannot be represented in the retained probe geometry"}))?;
                        continue;
                    }
                    selected.push(c.clone());
                    request.push(ContextCandidate{context:c.context,cache_k:k.clone(),cache_v:v.clone(),unified,host_extra_bytes:0,pipeline:c.pipeline});
                }
                if selected.is_empty(){continue;}
                let Some(mut plan)=retained_context_plan(&trial,&selected[0].split,names,&request,prompt) else{
                    report.record_trial(&json!({"status":"retained_probe_unresolved","candidates":selected,
                        "reason":"Retained probe plan cannot represent the requested geometry"}))?;
                    continue;
                };
                plan.probe=Some(RetainedProbeSpec{
                    devices:names.iter().zip(&identity.devices).zip(&free).map(|((name,&(domain,bus,device,function)),&dedicated_free)|RetainedDeviceBudget{
                        name:name.clone(),pci:format!("{domain:04x}:{bus:02x}:{device:02x}.{function:x}"),dedicated_free,
                    }).collect(),
                    refine_alignment:None,
                    interactive:Some(InteractiveRequest{
                        // Native v8 uses this field as the mandatory comparison list
                        // (also prevents deferral). Actual historical provenance is
                        // separately recorded using the real historical set.
                        historical_contexts:{let mut h:Vec<_>=selected.iter().filter(|c|recommended || historical.contains(c)).map(|c|c.context).collect();h.sort_unstable();h.dedup();h},
                        prompt_tokens:INTERACTIVE_SHAPE[0],generated_tokens:INTERACTIVE_SHAPE[1],
                        workload,incumbent_seconds:incumbent,
                    }),
                });
                report.update(|a|a.detail=Some(format!("Finding context fit and comparing finalists on retained weights: layers {:?}, mmap {}",group[0].split,group[0].mmap)));
                let mut conditions=BenchmarkConditions{shape:INTERACTIVE_SHAPE,before:benchmark_environment(&identity.devices,contention).await,
                    observed_pool:vec![],after:None};
                if aligned_floor>0 {
                    for c in &selected {
                        outcome.minimum_attempts.insert(c.clone(),MinimumProbeEvidence{rejected:false,unresolved:true,retry:None});
                    }
                }
                let worker_result={
                    let worker=run_context_worker_locked::<_,ContextBatchResult>(&trial,&plan,report,cancelled);
                    tokio::pin!(worker);
                    let mut tick=tokio::time::interval(Duration::from_secs(1));
                    loop {tokio::select!{r=&mut worker=>break r,_=tick.tick()=>conditions.observe(contention())}}
                };
                conditions.after=Some(benchmark_environment(&identity.devices,contention).await);
                let receipt=match worker_result {
                    Ok(receipt)=>receipt,
                    Err(err)=>{
                        check_cancelled(cancelled)?;
                        if err.contains("did not exit"){return Err(err);}
                        report.record_trial(&json!({"status":"retained_screen_unavailable","candidates":selected,"reason":err}))?;
                        outcome.unresolved=true;
                        continue;
                    }
                };
                let validation=valid_context_batch(&receipt,&plan,names.len());
                if let Some(reason)=&validation.issue {
                    report.record_trial(&json!({"status":"retained_screen_unusable","candidates":selected,
                        "validatedRows":validation.validated_rows,"reason":reason,"receipt":receipt}))?;
                    outcome.unresolved=true;
                }
                // run_context_worker_locked has joined the owned process.
                // Recheck physical resources after all its allocations are
                // released, not using global free-before/after as leak proof.
                let after=physical_free(&identity.devices).await?;
                let host_after=host_available_bytes();
                let mut completed=HashSet::new();
                let executed=&receipt.rows[..validation.validated_rows];
                // A comparison may only refer to a validated execution in this invocation.
                // Match requested AND effective geometry; do not accept an equivalent alias,
                // a metadata-only estimate, a sample from another batch, or an unscreened suffix.
                let mut sample_ids=HashSet::new();
                for comparison in &receipt.comparisons {
                    let Some(row)=executed.iter().find(|r|r.status=="screened" && comparison["context"]==r.context
                        && comparison.get("requestedPipeline")==Some(&json!(r.requested_pipeline))) else {
                        outcome.unresolved=true;
                        report.record_trial(&json!({"status":"interactive_sample_rejected","reason":"no matching validated screen","sample":comparison}))?;
                        continue;
                    };
                    let mut c=group[0].clone();c.context=row.context;c.pipeline=row.requested_pipeline;
                    // The server's real speculative algorithm is not the worker's MTP fit probe.
                    if e.mtp && comparison["status"]=="unsupported" {continue;}
                    if comparison["status"]!="measured" {
                        outcome.unresolved=true;
                        report.record_trial(&json!({"status":"interactive_sample_incomplete","candidate":c,"sample":comparison}))?;
                        continue;
                    }
                    let id=comparison["sampleId"].as_u64();
                    if id.is_none_or(|id|id==0 || !sample_ids.insert(id)){
                        outcome.unresolved=true;
                        report.record_trial(&json!({"status":"interactive_sample_rejected","candidate":c,"reason":"Duplicate or missing comparison ID","sample":comparison}))?;
                        continue;
                    }
                    let measurement=retained_comparison_rate(comparison,row,&c,&plan,metadata.map(Vec::as_slice).unwrap_or(&[]),&free,host,&conditions);
                    match measurement {
                        Ok(rate) => {
                            outcome.compared.insert(c.clone());
                            let seconds=workload_seconds(&rate,workload);
                            let prompt_hash=format!("{:x}",Sha256::digest(serde_json::to_vec(&comparison["promptTokenIds"]).map_err(|e|e.to_string())?));
                            let elapsed=comparison["prefillSeconds"].as_f64().unwrap_or_default()+comparison["decodeSeconds"].as_f64().unwrap_or_default();
                            let timing=TrialTiming{total_seconds:elapsed,phases:vec![PhaseTiming{name:"retained_inference".into(),seconds:elapsed,success:true}]};
                            report.record_trial(&json!({"status":"verified","source":"retained_interactive","candidate":c,"rate":rate,
                                "shape":INTERACTIVE_SHAPE,"promptHash":prompt_hash,"historical":historical.contains(&c),"timing":timing,
                                "physicalFree":free,"hostAvailable":host,"workloadSeconds":seconds}))?;
                            report.update(|a|a.trials.push(Trial::measured(&c.split,"measured",Some("256/64, weights retained".into()),timing)));
                            if recommended && c.context==reference && c.pipeline.is_some() {
                                if let Some(error)=names.iter().zip(&rate.allocated_gpu_mib_lower_bound)
                                    .map(|(name,actual)|{
                                        let row=metadata_rows.iter().find(|r|&r.name==name)?;
                                        let estimated=row.model.checked_add(row.context)?.checked_add(row.compute)?;
                                        Some((actual*1048576.).round() as i128-i128::from(estimated))
                                    }).collect::<Option<Vec<_>>>() {
                                    if error.len()==names.len() {
                                        let mut observed=correction.lock().map_err(|_|"context estimate correction lock failed")?;
                                        *observed=error.clone();
                                        report.record_trial(&json!({"status":"context_estimate_observed_error","candidate":c,
                                            "bytes":error.iter().map(|v|*v as i64).collect::<Vec<_>>(),
                                            "reason":"Validated actual allocation minus same-context metadata, used only for subsequent center estimation"}))?;
                                    }
                                }
                            }
                            outcome.measurements.push((c,rate));
                        }
                        other=>{
                            outcome.unresolved=true;
                            report.record_trial(&json!({"status":"interactive_sample_rejected","candidate":c,"reason":other.err().unwrap_or_else(||"Duplicate or missing comparison ID".into()),"sample":comparison}))?;
                        }
                    }
                }
                let mut reopened=Vec::new();
                for row in executed {
                    let mut c=selected[0].clone();
                    c.context=row.context;
                    c.pipeline=row.requested_pipeline;
                    completed.insert((c.context,c.pipeline));
                    if aligned_floor>0 {
                        let (rejected,unresolved,retry)=match row.status.as_str(){
                            "screened"|"equivalent"=>(false,false,None),
                            "allocation_exceeds_dedicated"=>{
                                let retry=row.allocation.as_ref().and_then(|a|a.iter().map(RetainedAllocation::lower_bound).collect::<Option<Vec<_>>>())
                                    .and_then(|gpu|MinimumRetryNeed{gpu,host:row.host_allocation,measured:true}.after_failure(&free,host));
                                (true,false,retry)
                            },
                            "allocation_oom"|"execution_oom"|"equivalent_kv_oom"=>
                                (true,false,minimum_retry_hint(&c,cache,names,&free,host)),
                            _=>(false,true,None),
                        };
                        if row.status=="deferred_ring"{outcome.minimum_attempts.remove(&c);}
                        else {outcome.minimum_attempts.insert(c.clone(),MinimumProbeEvidence{rejected,unresolved,retry});}
                    }
                    match row.status.as_str(){
                        "screened"|"equivalent"=>{
                            if !retained_screen_fits(row,&after,host_after) {
                                report.record_trial(&json!({"status":"retained_probe_unresolved","candidate":c,
                                    "reason":"Post-worker dedicated or host resources no longer cover observed allocation",
                                    "physicalFreeAfter":after,"hostAvailableAfter":host_after,"receipt":row}))?;
                                outcome.unresolved=true;
                                if aligned_floor>0 && row.status=="screened" {
                                    proven.push(ScreenedCandidate::from_row(c,row,[receipt.prompt_tokens,receipt.generated_tokens])
                                        .ok_or("validated screen lacks execution or allocation evidence")?);
                                }
                                continue;
                            }
                            if row.status=="equivalent" {
                                let mut original=c.clone();original.pipeline=None;
                                report.record_trial(&json!({"status":"retained_equivalent_geometry","candidate":c,"equivalentTo":original,"receipt":row}))?;
                                continue;
                            }
                            // Only independently executed rows carry timings. An alias
                            // has already been checked against its Auto proof in this
                            // exact invocation by valid_context_batch; don't manufacture
                            // aliases across workers, modes or resource snapshots.
                            proven.push(ScreenedCandidate::from_row(c,row,[receipt.prompt_tokens,receipt.generated_tokens])
                                .ok_or("validated screen lacks execution or allocation evidence")?);
                        }
                        "allocation_exceeds_dedicated"=>{
                            let lower=row.allocation.as_ref().and_then(|a|a.iter().map(RetainedAllocation::lower_bound).collect::<Option<Vec<_>>>())
                                .ok_or("validated retained allocation lacks exact byte lower bound")?;
                            report.record_trial(&json!({"status":"actual_gpu_allocation_exceeds_physical_free","candidate":c,
                                "phase":"retained_probe","pciDevices":identity.devices,"physicalFree":free,"requiredGpuBytesLowerBound":lower,
                                "allocatedGpuMiBLowerBound":lower.iter().map(|b|*b as f64/1048576.).collect::<Vec<_>>(),
                                "reason":"Observed retained allocation lower bound exceeds pre-load dedicated VRAM","receipt":row}))?;
                            outcome.rejected=true;
                            // A measured lower bound still rules out this
                            // exact geometry unless the new budget covers it.
                            if allocation_budget_reopened(&lower,&free,&after) && retained_screen_fits(row,&after,host_after)
                                && resource_rechecked.insert(c.clone()) {
                                report.record_trial(&json!({"status":"retained_probe_resource_recheck","candidate":c,
                                    "physicalFreeBefore":free,"physicalFreeAfter":after,"requiredGpuBytesLowerBound":lower,
                                    "reason":"Measured allocation now fits live resources; recheck same candidate before expanding splits"}))?;
                                reopened.push(c);
                            } else if after.len()!=lower.len() || lower.iter().zip(&after).all(|(need,have)|*need<=have.saturating_add(1048576)){
                                report.record_trial(&json!({"status":"retained_probe_unresolved","candidate":c,
                                    "reason":"Dedicated resources changed after failed probe; fresh proof still unavailable"}))?;
                                outcome.unresolved=true;
                            }
                        }
                        // Work not needed to find the upper boundary. It has no
                        // allocation/failure status. Final rejection can reopen it.
                        "deferred_ring"=>{},
                        "equivalent_kv_oom"=>{
                            report.record_trial(&json!({"status":"retained_equivalent_kv_oom","candidate":c,"receipt":row}))?;
                            outcome.rejected=true;
                        }
                        "allocation_oom"|"execution_oom"=>{
                            report.record_trial(&json!({"status":if row.status=="execution_oom" {"retained_execution_oom"} else {"retained_allocation_oom"},"candidate":c,"physicalFree":free,
                                "hostAvailable":host,"receipt":row}))?;
                            outcome.rejected=true;
                            // An unquantified OOM is a technical rejection for
                            // this exact request, not a bound on another state.
                        }
                        _=>{report.record_trial(&json!({"status":"retained_probe_unresolved","candidate":c,"receipt":row}))?;
                            outcome.unresolved=true;}
                    }
                }
                report.record_trial(&json!({"status":"retained_context_screen","candidates":selected,"physicalFree":free,
                    "hostAvailable":host,"physicalFreeAfter":after,"hostAvailableAfter":host_after,"receipt":receipt}))?;
                // Preserve completed receipts before narrowing any
                // unresolved suffix. A fatal refinement midpoint is not
                // promoted or rerun blindly.
                let mut remaining=selected.into_iter().filter(|c|!completed.contains(&(c.context,c.pipeline))).collect::<Vec<_>>();
                if validation.issue.is_none() && receipt.interrupted.as_deref()==Some("fatal_cuda_oom"){
                    outcome.unresolved=true;
                    if !remaining.is_empty(){
                        let first=remaining.remove(0);
                        report.record_trial(&json!({"status":"retained_probe_unresolved","candidate":first,
                            "reason":"Interrupted CUDA OOM after completed prefix; no quantitative bound for next probe"}))?;
                        if !remaining.is_empty(){
                            // Continue only requests that have not executed.
                            // The fatal row is deliberately not retried.
                            probe_queue.push_back(std::mem::take(&mut remaining));
                        }
                    }else if let Some(alignment)=plan.probe.as_ref().and_then(|p|p.refine_alignment){
                        if let Some((mid,pipeline))=retained_refinement_midpoint(&receipt.rows,alignment,&plan){
                            let mut c=group[0].clone();c.context=mid;c.pipeline=pipeline;
                            report.record_trial(&json!({"status":"retained_probe_unresolved","candidate":c,
                                "reason":"Fatal boundary probe; preserve completed bracket without blind retry"}))?;
                            // Native refinement already tried this bracket with the
                            // weights resident. Keep its proven endpoints; don't pay a
                            // second weight load to invent another midpoint after a
                            // fatal probe. This is not an OOM bound for another row.
                        }
                    }
                }
                if !remaining.is_empty(){
                    outcome.unresolved=true;
                    report.record_trial(&json!({"status":"retained_probe_unresolved","candidates":remaining,
                        "reason":"Worker interrupted before these candidates executed; no finalist promotion"}))?;
                }
                if !reopened.is_empty(){probe_queue.push_back(reopened);}
            }
            // Every feasible member of the requested window must be considered.
            // MTP, for example, still needs its actual server comparison.
            if recommended {
                outcome.required.extend(proven.iter().map(|p|p.candidate.clone()));
            }
            outcome.finalists.extend(proven);
        }
        Ok(outcome)
    }

    pub(super) async fn prepare_adaptive(launch:&Launch,report:&AttemptHandle,recommended:bool,requested_minimum:u32,policy:&str,
        seeds:&[crate::model_profiles::PlacementSeed],rejected:&[AdaptiveCandidate],cancelled:impl Fn()->bool,
        contention:impl Fn()->ContentionSnapshot)->Result<Prepared,String> {
        let start=Instant::now();
        let result=adaptive_search(launch,report,recommended,requested_minimum,policy,seeds,rejected,&cancelled,start,&contention).await;
        if let Err(err)=&result {
            let status=if cancelled() {"cancelled"} else if err.starts_with("No verified") {"no_feasible_placement"} else {"calibration_failed"};
            report.reason(status,err);
        }
        result
    }

    async fn adaptive_search(launch:&Launch,report:&AttemptHandle,recommended:bool,requested_minimum:u32,policy:&str,
        seeds:&[crate::model_profiles::PlacementSeed],rejected:&[AdaptiveCandidate],cancelled:&impl Fn()->bool,started:Instant,
        contention:&impl Fn()->ContentionSnapshot)->Result<Prepared,String> {
        check_cancelled(cancelled)?;
        if !matches!(base_ram_policy(policy),"off"|"light"|"balanced"|"aggressive")
            || (direct_ram_policy(policy) && base_ram_policy(policy)=="off") {return Err("invalid RAM offload policy".into());}
        if !context_worker_supported(launch) {return Err("Adaptive placement requires the retained interactive-comparison runtime. Update the runtime component before calibration; no unverified candidates will be benchmarked.".into());}
        let mut launch=launch.clone();
        set_value_arg(&mut launch.args,"--fit-target","0");
        let e=eligible(&launch.args,has_environment_override()).ok_or("unsupported adaptive launch configuration")?;
        if e.mtp && !read_json::<Value>(&launch.cwd.join("context-calibration.json"))
            .is_some_and(|marker|if e.draft {marker["externalMtpMetadata"]==true && marker["externalMtpRetainedWeights"]==true} else {marker["embeddedMtpMetadata"]==true && marker["embeddedMtpRetainedWeights"]==true}) {
            return Err("Runtime does not implement verified MTP retained-allocation screening for the selected draft model".into());
        }
        fs::create_dir_all(launch.state.join("profiles")).map_err(|e|e.to_string())?;
        let _lock=try_lock(&launch.state.join("locks/calibration.lock")).ok_or("another calibration holds the calibration lock")?;
        let default=estimate(e.request_context,&History::default());
        let mut prep=Prepared{state:launch.state.clone(),prompt:default[0],generate:default[1],ram:None,ram_mode:None,
            recommended_context:None,expected_pipeline:None,expected_cpu_layers:0,host_model_mib:None,file_backed_model_bytes:None,gpu_model_mib:vec![],allocation_pci:vec![]};
        report.status("discovering");
        let phase=Instant::now();
        let identity=match probe_checked(&launch,&e,&prep,cancelled).await {
            Ok(identity)=>identity,
            Err(err) if err=="native identity unavailable" && !cancelled()=>{
                let plan=single_device_identity_plan(&launch).ok_or("single-device metadata discovery unavailable")?;
                let data:IdentityDiscoveryResult=run_context_worker_locked(&launch,&plan,report,cancelled).await?;
                if data.schema!=4 || data.weight_loads!=0 || !data.seconds.is_finite() || data.seconds<0.
                    || data.full_layers==0 || data.devices.len()!=1 || data.rows.len()!=1
                    || data.rows[0].split!=[data.full_layers] || data.devices[0].name!="CUDA0"
                    || data.rows[0].search.weight_loads!=0 || data.rows[0].search.native_context==0
                    || data.rows[0].search.architecture.is_empty() {
                    return Err("invalid single-device metadata discovery".into());
                }
                let pci=pci_id(&data.devices[0].pci).ok_or("invalid single-device PCI identity")?;
                Identity{baseline:vec![data.full_layers],native_proportional:None,devices:vec![pci],native_fingerprint:None}
            }
            Err(err)=>return Err(err),
        };
        report.record_phase("identity_probe",phase,true);
        let full=identity.baseline.iter().sum::<u32>();
        let names:Vec<_>=(0..identity.devices.len()).map(|i|format!("CUDA{i}")).collect();
        let key=adaptive_cache_key(&launch,&identity.devices,recommended).ok_or("adaptive configuration identity unavailable")?;
        let worker_hash=if recommended {hash_file(&launch.cwd.join(CONTEXT_WORKER))} else {None};
        let learned=initialize_history(&launch.state,&key,identity.native_fingerprint.as_deref(),worker_hash.as_deref(),recommended);
        let workload=estimate(e.request_context,&learned);
        prep.prompt=workload[0];prep.generate=workload[1];
        let slots=if e.private_args.iter().any(|a|a=="--no-kv-unified") {
            e.private_args.windows(2).find(|p|p[0]=="--parallel").and_then(|p|p[1].parse::<u32>().ok()).ok_or("invalid slot count")?
        }else{1};
        let model=launch.args.windows(2).find(|p|canonical_flag(&p[0])=="--model").ok_or("missing model path")?;
        let native=crate::gguf::read_model_info(Path::new(&model[1])).and_then(|m|m.context_length).ok_or("native context metadata unavailable")?;
        let mut contexts=adaptive_contexts(e.context,recommended,native,slots,seeds,requested_minimum);
        if contexts.is_empty(){
            return Err(format!("No verified placement can be represented for the requested minimum of {requested_minimum} total tokens and model context limit"));
        }
        let initial_free=physical_free(&identity.devices).await?;
        report.update(|a|{a.key=Some(key.clone());a.context=Some(e.context);a.workload=Some(workload);
            a.baseline=Some(identity.baseline.clone());a.physical_free=initial_free.clone();});
        let requested=read_json::<bool>(&report.pending_path()).unwrap_or(false);
        let search_version=if recommended && requested_minimum>0 {"capacity-v4-minimum:"}else{"capacity-v2:"};
        let prior=profile(&launch.state,&key).filter(|p|p.full_layers==full)
            .or_else(||if requested{None}else{recover_interrupted_profile(report,&key,full,workload)})
            .map(|mut p|{
                if p.searched_min_context!=requested_minimum || ((recommended || direct_ram_policy(policy)) && !p.searched_policy.as_deref().is_some_and(|v|v.starts_with(search_version))) {
                    p.expanded=false;
                }
                p
            });
        if recommended {
            let maximum=*contexts.iter().max().ok_or("no native context")?;
            let alignment=slots.checked_mul(256).ok_or("context alignment overflow")?;
            let minimum=recommended_context_floor(slots,requested_minimum).ok_or("minimum calibration context overflow")?;
            if let Some(p)=&prior {for row in &p.rows {if row.context>=minimum && row.context<=maximum && row.context%alignment==0 && !contexts.contains(&row.context){contexts.push(row.context);}}}
        }
        let original_mode=e.private_args.windows(2).find(|p|p[0]=="--load-mode").map(|p|p[1].clone()).ok_or("missing loading mode")?;
        let mode=original_mode;
        let client=reqwest::Client::builder().no_proxy().redirect(reqwest::redirect::Policy::none()).build().map_err(|e|e.to_string())?;
        let phase=Instant::now();
        let recheck=if requested{vec![]}else{earlier_incomplete_benchmarks(report,&key)};
        let input=SearchInput{requested_minimum,baseline:&identity.baseline,native_proportional:identity.native_proportional.as_deref(),devices:&identity.devices,contexts,seeds,mode,explicit_pipeline:e.pipeline_parallelism,
            recommended,policy,slots,workload,prior:prior.as_ref(),requested,initial_free:initial_free.clone(),initial_host:host_available_bytes(),rejected,recheck:&recheck};
        let (saved_metadata,saved_payload,saved_correction)={
            let evidence=report.recovery_evidence.lock().map_err(|_|"recovery evidence lock failed")?;
            evidence.as_ref().filter(|p|!rejected.is_empty() && p.scope.key.as_deref()==Some(&key)
                && p.scope.baseline==identity.baseline && p.scope.devices==identity.devices
                && p.scope.policy==policy && p.scope.minimum==requested_minimum && p.scope.mode==input.mode
                && p.scope.pipeline==e.pipeline_parallelism && p.scope.slots==slots
                && p.scope.recommended==recommended && p.scope.workload==workload)
                .map(|p|(p.metadata.clone(),p.depth_payload.clone(),p.context_correction.clone())).unwrap_or_default()
        };
        let metadata_cache=MetadataCache::new(saved_metadata);
        let payload_cache=OnceLock::new();
        if saved_payload.is_some(){let _=payload_cache.set(saved_payload);}
        // Capacity hints depend on live resources. Recalculate hints using
        // cached metadata instead of reusing stale ordering decisions.
        let capacity_scanned=std::sync::Mutex::new(HashMap::new());
        let context_correction=ContextEstimateCorrection::new(saved_correction);
        let initial_placement=std::sync::atomic::AtomicBool::new(true);
        // Only complete resident samples from this search may trigger a close
        // comparison on the *next* still-resident family. No retrospective reload.
        let best_resident=std::sync::Mutex::new(None::<f64>);
        let selected=run_candidate_flow(input,report,cancelled,
            || async {Ok((physical_free(&identity.devices).await?,host_available_bytes()))},
            || benchmark_environment(&identity.devices,contention),
            |candidates,historical,minimum_history| {
                let launch=&launch;let identity=&identity;let names=&names;let cache=&metadata_cache;let payload=&payload_cache;let capacity=&capacity_scanned;let correction=&context_correction;let best=&best_resident;
                let initial=initial_placement.swap(false,std::sync::atomic::Ordering::Relaxed);
                async move {
                    let incumbent=*best.lock().map_err(|_|"interactive incumbent lock failed")?;
                    let out=schedule_candidates(launch,candidates,identity,names,cache,payload,capacity,correction,workload,&historical,recommended,requested_minimum,initial,incumbent,&minimum_history,rejected,contention,report,cancelled).await?;
                    let mut current=best.lock().map_err(|_|"interactive incumbent lock failed")?;
                    for (_,rate) in &out.measurements {let t=workload_seconds(rate,workload);*current=Some(current.map_or(t,|a|a.min(t)));}
                    Ok(out)
                }
            },
            |c,free,host,historical| {
                let launch=&launch;let prep=&prep;let identity=&identity;let names=&names;let client=&client;let learned=&learned;let cache=&metadata_cache;
                async move {
                    let trial=candidate_launch(launch,&c);
                    let trial_e=eligible(&trial.args,has_environment_override()).ok_or("invalid trial configuration")?;
                    let shape=benchmark_workload(trial_e.request_context,learned);
                    report.record_trial(&json!({"status":"started","candidate":c,"physicalFree":free,"hostAvailable":host,"shape":shape,"args":trial_e.private_args,"historical":historical}))?;
                    evaluate_candidate(&c,names,free,host,historical,shape,workload,report,cancelled,
                        |candidate| async move {estimate_candidate(launch,&candidate,identity,names,cache,report,cancelled).await},
                        || async {measure(&trial,&trial_e,prep,identity,shape,&c.split,client,cancelled,c.split.iter().sum::<u32>()!=full,contention,report).await}
                    ).await
                }
            },|rows| {
                if requested {return Ok(());}
                let p=Profile{searched_min_context:requested_minimum,schema:3,key:key.clone(),full_layers:full,searched_free:initial_free.clone(),searched_policy:None,
                    prompt_tokens:workload[0],generated_tokens:workload[1],rows:rows.to_vec(),expanded:false,
                    observed_at:learned.total,calibration_seconds:Some(started.elapsed().as_secs_f64())};
                write_json(&launch.state.join("profiles").join(format!("{key}.json")),&p).map_err(|e|e.to_string())
            }).await?;
        {
            let mut evidence=report.recovery_evidence.lock().map_err(|_|"recovery evidence lock failed")?;
            if let Some(p)=evidence.as_mut().filter(|p|p.scope.key.as_deref()==Some(&key)) {
                p.metadata=metadata_cache.into_inner().map_err(|_|"metadata cache lock failed")?;
                p.context_correction=context_correction.into_inner().map_err(|_|"context estimate correction lock failed")?;
            }
        }
        if selected.reused {
            if let Some(mut saved)=prior.clone() {
                let changed=saved.rows.iter().zip(&selected.rows).any(|(a,b)|a.qualified!=b.qualified);
                if changed {
                    saved.rows=selected.rows;
                    write_json(&launch.state.join("profiles").join(format!("{key}.json")),&saved).map_err(|e|e.to_string())?;
                }
            }
            return Ok(adaptive_prepared(prep,report,&key,full,&selected.row,recommended,"cache_reused"));
        }
        report.record_phase("candidate_scan",phase,true);
        check_cancelled(cancelled)?;
        if adaptive_cache_key(&launch,&identity.devices,recommended).as_deref()!=Some(&key) || !context_worker_supported(&launch) {
            return Err("adaptive configuration or runtime changed during calibration".into());
        }
        let mut saved_rows=if requested {prior.as_ref().map(|p|p.rows.clone()).unwrap_or_default()}else{vec![]};
        for row in selected.rows {merge_measurement_for_workload(&mut saved_rows,row,workload);}
        let chosen_key=measurement_key(&selected.row);
        for row in &mut saved_rows {if !row.sample_pairs.is_empty(){row.qualified=measurement_key(row)==chosen_key;}}
        let saved=Profile{searched_min_context:requested_minimum,schema:3,key:key.clone(),full_layers:full,searched_free:initial_free,searched_policy:Some(format!("{search_version}{policy}")),prompt_tokens:workload[0],generated_tokens:workload[1],
            rows:saved_rows,expanded:true,observed_at:learned.total,calibration_seconds:Some(started.elapsed().as_secs_f64())};
        write_json(&launch.state.join("profiles").join(format!("{key}.json")),&saved).map_err(|e|e.to_string())?;
        write_json(&report.pending_path(),&false).map_err(|e|e.to_string())?;
        Ok(adaptive_prepared(prep,report,&key,full,&selected.row,recommended,"calibrated"))
    }

    struct SearchInput<'a> {
        baseline:&'a [u32],
        native_proportional:Option<&'a [u32]>,
        devices:&'a [PciId],
        contexts:Vec<u32>,
        seeds:&'a [crate::model_profiles::PlacementSeed],
        mode:String,
        explicit_pipeline:Option<bool>,
        recommended:bool,
        requested_minimum:u32,
        policy:&'a str,
        slots:u32,
        workload:[u32;2],
        prior:Option<&'a Profile>,
        requested:bool,
        initial_free:Vec<u64>,
        initial_host:Option<u64>,
        rejected:&'a [AdaptiveCandidate],
        recheck:&'a [AdaptiveCandidate],
    }

    #[derive(Clone,PartialEq,Eq)]
    struct RecoveryScope {
        key:Option<String>,
        baseline:Vec<u32>,
        devices:Vec<PciId>,
        mode:String,
        pipeline:Option<bool>,
        recommended:bool,
        minimum:u32,
        slots:u32,
        policy:String,
        workload:[u32;2],
        maximum:u32,
    }
    // A final-server rejection is part of the same load operation. Preserve
    // validated native bounds, screens, exact attempted windows and samples
    // across its retries, but never across a different search identity.
    #[derive(Clone)]
    pub(super) struct RecoveryEvidence {
        scope:RecoveryScope,
        rows:Vec<Rate>,
        proofs:Vec<FrontierProof>,
        attempted:HashSet<AdaptiveCandidate>,
        resident_samples:HashSet<(u32,Vec<u32>,Option<String>,Option<bool>)>,
        weight_bounds:HashMap<Vec<u32>,Vec<u64>>,
        minimum_plan:HashMap<Vec<u32>,MinimumCutMemory>,
        minimum_history:MinimumProbeHistory,
        minimum_rejected_splits:HashSet<Vec<u32>>,
        minimum_excluded_depths:HashSet<u32>,
        depth_payload:Option<DepthPayloadProof>,
        payload_excluded:HashSet<u32>,
        metadata:HashMap<AdaptiveCandidate,Vec<ContextMemoryRow>>,
        context_correction:Vec<i128>,
    }

    struct SearchSelection {
        row:Rate,
        rows:Vec<Rate>,
        reused:bool,
    }

    enum TrialOutcome {
        Verified(Rate),
        Failed { oom:bool },
        WeightBound(Vec<u64>),
    }

    fn matches_candidate(row:&Rate,c:&AdaptiveCandidate)->bool {
        row.context==c.context && row.split==c.split && row.load_mode.as_deref()==Some(c.mmap.as_str())
            && c.pipeline.is_none_or(|p|row.pipeline_parallelism==Some(p))
    }

    fn qualify_selection(rows:&mut [Rate],winner:&Rate)->Rate {
        let key=measurement_key(winner);
        let mut selected=winner.clone();
        for row in rows {
            if !row.sample_pairs.is_empty(){
                row.qualified=measurement_key(row)==key;
                if row.qualified {selected=row.clone();}
            }
        }
        selected
    }

    // Assigned weight bounds apply to all contexts/mmap/pipeline modes of
    // this split. Actual total allocation bounds only guide local transfers;
    // they cannot exclude another geometry.
    fn retained_split_bound(report:&AttemptHandle,split:&[u32],devices:&[PciId],free:&[u64],weights_only:bool)->Option<Vec<u64>> {
        use std::io::BufRead;
        let file=File::open(report.archive_dir().join("trials.jsonl")).ok()?;
        std::io::BufReader::new(file).lines().map_while(Result::ok).filter_map(|line| {
            let entry:Value=serde_json::from_str(&line).ok()?;
            let t=&entry["trial"];
            if t["candidate"]["split"]!=json!(split) || t["pciDevices"]!=json!(devices){return None;}
            let required:Vec<u64>=match t["status"].as_str()? {
                "known_weight_bound"=>serde_json::from_value(t["requiredModelBytes"].clone()).ok()?,
                "actual_gpu_allocation_exceeds_physical_free" if !weights_only=>serde_json::from_value(t["requiredGpuBytesLowerBound"].clone()).ok()?,
                _=>return None,
            };
            (required.len()==free.len() && required.iter().zip(free).any(|(n,f)|n>f)).then_some(required)
        }).min_by_key(|r|r.iter().zip(free).fold(0u64,|s,(&n,&f)|s.saturating_add(n.saturating_sub(f))))
    }

    // These proofs are local to one search identity (KV settings, slots, PCI
    // order, model and runtime). Only evaluate() can produce a performance row.
    #[derive(Clone)]
    struct FrontierProof {
        screen: ScreenedCandidate,
        historical: bool,
        required: bool,
        standby: bool,
        conditions: BenchmarkConditions,
    }

    impl FrontierProof {
        fn comparable_now(&self, now: &BenchmarkEnvironment) -> bool {
            self.conditions.stable_pool(&now.pool) && self.conditions.quality(now) == 0
        }

        fn projected_seconds(&self, workload: [u32; 2]) -> f64 {
            let s = &self.screen;
            f64::from(workload[0]) * s.prefill_seconds / f64::from(s.shape[0])
                + f64::from(workload[1]) * s.decode_seconds / f64::from(s.shape[1])
        }
    }

    // Rank the whole discovery wave, not each split as soon as it returns.
    // This order alone cannot eliminate a candidate. In particular, the native
    // standby list contains halving steps; a faster component can make a
    // smaller step competitive, even with a successful boundary in hand.
    fn order_frontier(proofs: &mut [FrontierProof]) {
        let later: HashSet<_> = proofs.iter().filter(|p| !p.required && !p.historical && (p.standby ||
            proofs.iter().any(|q| q.screen.dominates_screen(&p.screen))))
            .map(|p| p.screen.candidate.clone()).collect();
        proofs.sort_by_key(|p| {
            let c = &p.screen.candidate;
            (later.contains(c), std::cmp::Reverse(c.context), c.pipeline)
        });
    }

    // Stop only on a single live snapshot with no outstanding competitive
    // proof. Keep deferred proofs: an OOM, Auto changing state, new contention,
    // or loss of the representative's *measured* allocation can reopen them.
    // A short screen never enters the rate cache or wins a placement.
    async fn settle_frontier<R,RF,C,CF,E,EF>(proofs:&[FrontierProof], depth:Option<u32>,
        devices:&[PciId], full:u32, contexts:&[u32], workload:[u32;2], policy:&str,
        explicit_pipeline:Option<bool>, excluded:&[AdaptiveCandidate], report:&AttemptHandle,
        resident_samples:&HashSet<(u32,Vec<u32>,Option<String>,Option<bool>)>, attempted:&mut HashSet<AdaptiveCandidate>, weight_bounds:&mut HashMap<Vec<u32>,Vec<u64>>,
        rows:&mut Vec<Rate>, cancelled:&impl Fn()->bool, resources:&R, environment:&C,
        evaluate:&mut E, checkpoint:&mut impl FnMut(&[Rate])->Result<(),String>
    )->Result<(Vec<u64>,Option<u64>,BenchmarkEnvironment,bool),String>
    where R:Fn()->RF,RF:std::future::Future<Output=Result<(Vec<u64>,Option<u64>),String>>,
        C:Fn()->CF,CF:std::future::Future<Output=BenchmarkEnvironment>,
        E:FnMut(AdaptiveCandidate,Vec<u64>,Option<u64>,bool)->EF,EF:std::future::Future<Output=Result<TrialOutcome,String>> {
        let mut unresolved = false;
        loop {
            check_cancelled(cancelled)?;
            let (free, host) = resources().await?;
            let now = environment().await;
            let live: Vec<_> = rows.iter().filter(|r| adaptive_winner(std::slice::from_ref(*r),
                devices,full,contexts,&free,host,workload,policy,explicit_pipeline,excluded).is_some()).collect();
            let mut deferred = Vec::new();
            let mut changed = Vec::new();
            let mut next = None;
            for p in proofs {
                let s = &p.screen;
                let c = &s.candidate;
                if depth.is_some_and(|n| c.split.iter().sum::<u32>() != n) || attempted.contains(c)
                    || excluded.iter().any(|e| e.context == c.context && e.split == c.split && e.mmap == c.mmap
                        && (e.pipeline == c.pipeline || e.pipeline == Some(s.pipeline))) { continue; }
                if weight_bounds.get(&c.split).is_some_and(|w| w.len()==free.len() && w.iter().zip(&free).any(|(n,f)|n>f)) { continue; }
                if !s.fits(&free,host) {
                    changed.push(json!({"candidate":c,"requiredGpuBytes":s.gpu_bytes,"requiredHostBytes":s.host_bytes}));
                    continue;
                }
                if live.iter().any(|r| s.matches_rate(r)) { continue; }
                // A smaller halving step is a fallback, NOT another mode finalist.
                // The resident shortlist already ran its strongest challengers. If
                // the representative stops fitting, `live` no longer contains it.
                let family=|q:&FrontierProof|q.screen.candidate.split==c.split && q.screen.candidate.mmap==c.mmap
                    && q.screen.pipeline==s.pipeline && q.screen.draft_pipeline==s.draft_pipeline;
                if p.standby && !p.historical {
                    if let Some((q,r))=proofs.iter().filter(|q|family(q)).find_map(|q|live.iter().copied()
                        .find(|r|q.screen.matches_rate(r)).map(|r|(q,r))) {
                        let a=q.projected_seconds(workload);let b=p.projected_seconds(workload);
                        // Short screens have token-scale timing noise. Compare relative
                        // projections *within the family*, not short-vs-long TPS as a
                        // veto. For a server-only family reopen its strongest positive
                        // challenger, or one diagnostic alternative to a slow boundary.
                        let resolution=a/f64::from(q.screen.shape[1])+b/f64::from(s.shape[1]);
                        let strongest=proofs.iter().filter(|other|other.standby && family(other) && other.screen.fits(&free,host))
                            .min_by(|a,b|a.projected_seconds(workload).total_cmp(&b.projected_seconds(workload))
                                .then_with(||b.screen.candidate.context.cmp(&a.screen.candidate.context)));
                        let already_sampled=proofs.iter().filter(|other|other.standby && family(other)).any(|other|
                            live.iter().any(|r|other.screen.matches_rate(r)));
                        let reopen=!resident_samples.contains(&(r.context,r.split.clone(),r.load_mode.clone(),r.pipeline_parallelism))
                            && !already_sampled && strongest.is_some_and(|best|best.screen.candidate==*c)
                            && (b+resolution<a || b+resolution<workload_seconds(r,workload));
                        if !reopen {
                            deferred.push(json!({"candidate":c,"representativeContext":r.context,"reason":"fitting measured family; no independent competitive evidence"}));
                            continue;
                        }
                    }
                }
                let projected = p.projected_seconds(workload);
                let witness = if p.required || p.historical || !p.comparable_now(&now) { None } else {
                    proofs.iter().filter(|q| q.screen.candidate.split.iter().sum::<u32>() == c.split.iter().sum::<u32>()
                        && q.screen.dominates_screen(s) && q.screen.fits(&free,host) && q.comparable_now(&now))
                        .find_map(|q| live.iter().copied().find(|r| q.screen.matches_rate(r) && !r.sample_pairs.is_empty()
                            && r.conditions.as_ref().is_some_and(|k| k.stable_pool(&now.pool) && k.quality(&now)==0)
                            && workload_seconds(r,workload) <= projected))
                };
                if let Some(r) = witness {
                    deferred.push(json!({"candidate":c,"representative":{"context":r.context,"split":r.split,
                        "mmap":r.load_mode,"pipeline":r.pipeline_parallelism},"projectedScreenSeconds":projected,
                        "sustainedWorkloadSeconds":workload_seconds(r,workload)}));
                    continue;
                }
                next = Some(p);
                break;
            }
            let Some(p) = next else {
                if !changed.is_empty() || !deferred.is_empty() {
                    report.record_trial(&json!({"status":"frontier_evidence_checked","deferred":deferred,
                        "noLongerFits":changed,"physicalFree":free,"hostAvailable":host,"environment":now}))?;
                }
                return Ok((free,host,now,unresolved || !changed.is_empty()));
            };
            let c = &p.screen.candidate;
            attempted.insert(c.clone());
            report.update(|a|a.detail=Some(format!("Measuring finalist {} tokens, layers {:?}, mmap {}, pipeline {:?}",c.context,c.split,c.mmap,c.pipeline)));
            report.record_trial(&json!({"status":"frontier_finalist","candidate":c,"historical":p.historical,
                "fromStandby":p.standby,"screenShape":p.screen.shape,"screenProjectedSeconds":p.projected_seconds(workload)}))?;
            match evaluate(c.clone(),free,host,p.historical).await? {
                TrialOutcome::Verified(rate) => { merge_measurement_for_workload(rows,rate,workload); checkpoint(rows)?; }
                TrialOutcome::Failed{oom} => { unresolved |= !oom; }
                TrialOutcome::WeightBound(weights) => { weight_bounds.insert(c.split.clone(),weights); }
            }
        }
    }

    // One lifecycle for Custom, Recommended, warm cache, and authorized RAM.
    // Backend injection is the real native measurement boundary; tests execute
    // this same loop and allocation decision, without spawning a GPU process.
    async fn run_candidate_flow<R,RF,C,CF,S,SF,E,EF>(input:SearchInput<'_>,report:&AttemptHandle,cancelled:&impl Fn()->bool,
        resources:R,environment:C,mut schedule:S,mut evaluate:E,mut checkpoint:impl FnMut(&[Rate])->Result<(),String>)->Result<SearchSelection,String>
    where R:Fn()->RF,RF:std::future::Future<Output=Result<(Vec<u64>,Option<u64>),String>>,
        C:Fn()->CF,CF:std::future::Future<Output=BenchmarkEnvironment>,
        S:FnMut(Vec<AdaptiveCandidate>,HashSet<AdaptiveCandidate>,MinimumProbeHistory)->SF,SF:std::future::Future<Output=Result<DiscoveryOutcome,String>>,
        E:FnMut(AdaptiveCandidate,Vec<u64>,Option<u64>,bool)->EF,EF:std::future::Future<Output=Result<TrialOutcome,String>> {
        let SearchInput{baseline,native_proportional,devices,mut contexts,seeds,mode,explicit_pipeline,recommended,requested_minimum,policy,slots,workload,prior,requested,initial_free,initial_host,rejected,recheck}=input;
        let direct=direct_ram_policy(policy);
        let base_policy=base_ram_policy(policy);
        let full=baseline.iter().sum::<u32>();
        let alignment=slots.checked_mul(256).ok_or("context alignment overflow")?;
        let shape=benchmark_workload(0,&History::default());
        // Use only the requested loading and pipeline configuration. Auto, when
        // explicitly selected, delegates fallback to the native scheduler.
        // Preserve compatible historical measurements, but never rank another mode.
        let compatible_prior=prior.map(|p| {
            let mut p=p.clone();
            if p.searched_min_context!=requested_minimum {p.expanded=false;}
            p.rows.retain(|r|r.load_mode.as_deref()==Some(mode.as_str())
                && explicit_pipeline.is_none_or(|v|r.pipeline_parallelism==Some(v)));
            p
        });
        let prior=compatible_prior.as_ref();
        let minimum=if recommended && requested_minimum>0 {recommended_context_floor(slots,requested_minimum).ok_or("minimum context overflow")?}else{0};
        contexts.retain(|&n|n>=minimum && sustained_context_fits(n,slots,shape));
        if full==0 || contexts.is_empty() || alignment==0 {
            return Err("No verified placement can be represented for the requested model and slots".into());
        }
        let mut excluded=rejected.to_vec();
        let scope=RecoveryScope{
            key:attempt(&report.state,&report.model_id).filter(|a|a.id==report.id).and_then(|a|a.key),
            baseline:baseline.to_vec(),devices:devices.to_vec(),mode:mode.clone(),pipeline:explicit_pipeline,
            recommended,minimum:requested_minimum,slots,policy:policy.into(),workload,
            maximum:*contexts.iter().max().ok_or("missing native context")?,
        };
        let resume=report.recovery_evidence.lock().map_err(|_|"recovery evidence lock failed")?
            .as_ref().filter(|p|!rejected.is_empty() && p.scope==scope).cloned();
        if !requested && !rejected.is_empty() {
            let mut rows=prior.map(|p|p.rows.clone()).unwrap_or_default();
            if let Some(p)=&resume {for row in &p.rows {merge_measurement_for_workload(&mut rows,row.clone(),workload);}}
            if let Some(winner)=adaptive_winner(&rows,devices,full,&contexts,&initial_free,initial_host,workload,policy,explicit_pipeline,&excluded).cloned() {
                let row=qualify_selection(&mut rows,&winner);
                report.record_trial(&json!({"status":"final_recovery_saved_alternative","rate":row,
                    "physicalFree":initial_free,"rejected":rejected,"reason":"Try compatible previously measured placement before additional discovery"}))?;
                return Ok(SearchSelection{row,rows,reused:true});
            }
        }
        if !requested {
            if let Some(p)=prior.filter(|p|p.expanded && p.rows.iter().any(Rate::is_qualified)) {
                if let Some(row)=adaptive_winner(&p.rows,devices,full,&contexts,&initial_free,initial_host,workload,policy,explicit_pipeline,&excluded) {
                    let previous=p.searched_policy.as_deref().map(|v|v.strip_prefix("capacity-v4-minimum:").or_else(||v.strip_prefix("capacity-v3-minimum:")).or_else(||v.strip_prefix("capacity-v2:")).unwrap_or(v));
                    let same_search=previous.is_some_and(|previous| {
                        if direct {previous==policy}
                        else {!direct_ram_policy(previous) && (previous == policy || (policy == "light" && matches!(previous,"balanced"|"aggressive"))
                            || (matches!(previous,"balanced"|"aggressive") && matches!(policy,"balanced"|"aggressive")))}
                    });
                    let resources_covered=p.searched_free.len()==initial_free.len() && initial_free.iter().zip(&p.searched_free).all(|(now,then)|now<=then);
                    if (!direct && row.split.iter().sum::<u32>()==full && !previous.is_some_and(direct_ram_policy)) || (same_search && resources_covered) {
                        let mut rows=p.rows.clone();
                        let row=qualify_selection(&mut rows,row);
                        return Ok(SearchSelection{row,rows,reused:true});
                    }
                }
            }
        }
        report.status("calibrating");
        let mut rows=if requested {vec![]}else{prior.map(|p|p.rows.clone()).unwrap_or_default()};
        let (mut proofs,mut attempted,mut resident_samples,mut weight_bounds,mut minimum_plan,mut minimum_history,
            mut minimum_rejected_splits,mut minimum_excluded_depths,mut depth_payload,mut payload_excluded):
            (Vec<FrontierProof>,HashSet<AdaptiveCandidate>,HashSet<(u32,Vec<u32>,Option<String>,Option<bool>)>,
             HashMap<Vec<u32>,Vec<u64>>,HashMap<Vec<u32>,MinimumCutMemory>,MinimumProbeHistory,
             HashSet<Vec<u32>>,HashSet<u32>,Option<DepthPayloadProof>,HashSet<u32>)=
            if let Some(p)=resume {
                for row in p.rows {merge_measurement_for_workload(&mut rows,row,workload);}
                for proof in &p.proofs {
                    let n=proof.screen.candidate.context;
                    if n>=minimum && n<=scope.maximum && n%alignment==0 && !contexts.contains(&n){contexts.push(n);}
                }
                report.record_trial(&json!({"status":"final_recovery_resume_evidence","rows":rows.len(),"screens":p.proofs.len(),
                    "attempted":p.attempted.len(),"weightBounds":p.weight_bounds.len(),"minimumCuts":p.minimum_plan.len(),
                    "minimumAttempts":p.minimum_history.len(),"reason":"Continue the same load using prior validated discovery evidence"}))?;
                (p.proofs,p.attempted,p.resident_samples,p.weight_bounds,p.minimum_plan,p.minimum_history,
                    p.minimum_rejected_splits,p.minimum_excluded_depths,p.depth_payload,p.payload_excluded)
            }else{Default::default()};
        let base_contexts=contexts.clone();
        let maximum=*base_contexts.iter().max().ok_or("missing native context")?;
        let seed_split=|seed:&crate::model_profiles::PlacementSeed| {
            if seed.tensor_split.is_empty(){Some(baseline.to_vec())}else{seed_layer_split(seed,full,baseline.len())}
        };
        let historical_candidate=|c:&AdaptiveCandidate| {
            seeds.iter().any(|s|s.context==c.context && seed_split(s).as_ref()==Some(&c.split) && s.mmap==(c.mmap=="mmap"))
                || prior.is_some_and(|p|p.rows.iter().any(|r|matches_candidate(r,c)))
                || recheck.iter().any(|r|r.context==c.context && r.split==c.split && r.mmap==c.mmap
                    && (r.pipeline==c.pipeline || c.pipeline.is_none()))
        };
        if !rows.is_empty(){checkpoint(&rows)?;}
        let mut previous_depth_winner:Option<Rate>=None;
        let first_depth=if direct {full.checked_sub(1).filter(|&n|n>0).ok_or("No partial GPU placement exists for this model")?}else{full};
        let mut depths:VecDeque<u32>=(1..=first_depth).rev().collect();
        if direct {
            report.record_trial(&json!({"status":"direct_ram_entry","policy":base_policy,
                "initialGpuLayers":first_depth,"fullLayers":full,"initialCpuLayers":full-first_depth,
                "reason":"Explicit partial RAM placement selected; begin the existing partial-residency policy immediately, without a full-GPU allocation or failure prerequisite"}))?;
            report.status("calibrating_ram");
        }
        while let Some(depth)=depths.pop_front() {
            check_cancelled(cancelled)?;
            // Resource changes can reopen a previously impossible suffix.
            // Revisit it before choosing any lower-residency result.
            if let Some(p)=&depth_payload{
                let (free,host)=resources().await?;
                let mut reopened:Vec<_>=payload_excluded.iter().copied().filter(|d|!p.excludes(*d,&free)
                    && (minimum==0 || minimum_depth_has_work(*d,&free,host,&minimum_plan,&weight_bounds,&minimum_history))).collect();
                if !reopened.is_empty(){
                    reopened.sort_unstable_by(|a,b|b.cmp(a));
                    for d in &reopened{payload_excluded.remove(d);}
                    previous_depth_winner=None;
                    report.record_trial(&json!({"status":"depth_payload_resource_recheck","gpuLayers":reopened,
                        "physicalFree":free,"reason":"Current dedicated resources cover previously excluded target payload; revisit higher residency before choosing"}))?;
                    depths.push_front(depth);
                    for d in reopened.into_iter().rev(){if minimum>0 {depths.retain(|n|*n!=d);} depths.push_front(d);}
                    continue;
                }
                if depth<full && p.excludes(depth,&free){
                    payload_excluded.insert(depth);
                    report.record_trial(&json!({"status":"placement_depth_weight_exhausted","gpuLayers":depth,
                        "source":"native_layer_payload","requiredPayloadBytes":p.required(depth),"physicalFree":free,"pciDevices":devices,
                        "reason":"Conservative native target-only layer payload exceeds aggregate dedicated memory for every cut; no context estimate or weight load needed"}))?;
                    continue;
                }
            }
            if minimum>0 {
                let (free,host)=resources().await?;
                let mut reopened=minimum_excluded_depths.iter().copied().filter(|d|!minimum_depth_exhausted(*d,&free,&minimum_plan)
                    && minimum_depth_has_work(*d,&free,host,&minimum_plan,&weight_bounds,&minimum_history)).collect::<Vec<_>>();
                if !reopened.is_empty(){
                    reopened.sort_unstable_by(|a,b|b.cmp(a));
                    for d in &reopened{minimum_excluded_depths.remove(d);}
                    previous_depth_winner=None;
                    report.record_trial(&json!({"status":"minimum_context_depth_resource_recheck","gpuLayers":reopened,"minimumContext":minimum,"physicalFree":free}))?;
                    depths.push_front(depth);
                    for d in reopened.into_iter().rev(){if minimum>0 {depths.retain(|n|*n!=d);} depths.push_front(d);}
                    continue;
                }
                if depth<full && minimum_depth_exhausted(depth,&free,&minimum_plan){
                    minimum_excluded_depths.insert(depth);
                    report.record_trial(&json!({"status":"minimum_context_depth_exhausted","gpuLayers":depth,"minimumContext":minimum,"physicalFree":free,"pciDevices":devices,
                        "reason":"Every cut has a validated fixed payload exceeding dedicated memory"}))?;
                    continue;
                }
            }
            let mut depth_unresolved=false;
            let mut capacity_hints=HashMap::<Vec<u32>,u32>::new();
            let mut weight_rejected_splits=HashSet::<Vec<u32>>::new();
            if depth<full && base_policy=="light" && previous_depth_winner.is_some(){break;}
            let stage_policy=if depth==full{"off"}else{policy};
            let mut frontier=VecDeque::<Vec<u32>>::new();
            let mut queued=HashSet::<Vec<u32>>::new();
            let push=|split:Vec<u32>,queue:&mut VecDeque<Vec<u32>>,seen:&mut HashSet<Vec<u32>>| {
                if split.len()==baseline.len() && split.iter().sum::<u32>()==depth && seen.insert(split.clone()) {queue.push_back(split);}
            };
            // Historical successful placements are explicit challengers, not
            // presumed performance winners. Start from them and the native
            // allocation baseline, plus a live-free proportional alternative.
            for seed in seeds {
                if let Some(split)=seed_split(seed).filter(|_|base_contexts.contains(&seed.context) || (recommended && requested_minimum>0)) {push(split,&mut frontier,&mut queued);}
            }
            if let Some(p)=prior {for r in &p.rows {if base_contexts.contains(&r.context) || (recommended && requested_minimum>0){push(r.split.clone(),&mut frontier,&mut queued);}}}
            for c in recheck {if base_contexts.contains(&c.context){push(c.split.clone(),&mut frontier,&mut queued);}}
            if depth==full {
                push(baseline.to_vec(),&mut frontier,&mut queued);
                if let Some(native)=native_proportional {push(native.to_vec(),&mut frontier,&mut queued);}
            }
            else {
                let parent=previous_depth_winner.as_ref().map(|r|r.split.as_slice()).filter(|s|s.iter().sum::<u32>()==depth+1)
                    .unwrap_or(baseline);
                for split in residency_neighbors(parent){push(split,&mut frontier,&mut queued);}
                if let Some(split)=proportional_split(depth,&baseline.iter().map(|&v|u64::from(v)).collect::<Vec<_>>()){push(split,&mut frontier,&mut queued);}
            }
            let (live_free,_)=resources().await?;
            if let Some(split)=proportional_split(depth,&live_free){push(split,&mut frontier,&mut queued);}
            report.record_trial(&json!({"status":"placement_frontier","gpuLayers":depth,"seeds":frontier,
                "reason":"Evaluate each distinct initial placement with the requested local context window"}))?;
            let (depth_best,free,host,_now) = loop {
                check_cancelled(cancelled)?;
                let mut wave: Vec<_> = frontier.drain(..).collect();
                if minimum>0 {
                    let (free,host)=resources().await?;
                    wave.sort_by_key(|s|minimum_plan.get(s).map(|p|(p.excludes(&free),p.order_key(&free,host))).unwrap_or((false,(0,u64::MAX))));
                }
                let mut discovered = Vec::new();
                let mut seen = HashSet::new();
                let mut wave_rejected = false;
                for split in &wave {
                    {
                        let mode=&mode;
                        check_cancelled(cancelled)?;
                        let (free,host) = resources().await?;
                        if minimum>0 && !minimum_cut_has_work(split,&free,host,&minimum_history) {
                            for e in minimum_history.iter().filter(|(c,_)|&c.split==split).map(|(_,e)|e) {
                                depth_unresolved|=e.unresolved;
                                wave_rejected|=e.rejected;
                            }
                            report.record_trial(&json!({"status":"minimum_context_window_evidence_reused","split":split,
                                "physicalFree":free,"hostAvailable":host,"reason":"Already attempted exact local window; retain previous samples and screens; no new allocation witness"}))?;
                            continue;
                        }
                        if depth_payload.as_ref().is_some_and(|p|p.excludes(depth,&free)){
                            wave_rejected=true;
                            break;
                        }
                        if minimum>0 {
                            if let Some(fixed)=minimum_plan.get(split).and_then(|p|p.fixed.as_ref()).filter(|n|weights_exceed_physical(n,&free)){
                                report.record_trial(&json!({"status":"minimum_context_payload_exceeds_physical_free",
                                    "candidate":AdaptiveCandidate{context:minimum,split:split.clone(),mmap:mode.clone(),pipeline:explicit_pipeline},
                                    "minimumContext":minimum,"requiredGpuBytesLowerBound":fixed,"physicalFree":free,"pciDevices":devices,
                                    "reason":"Cached exact mandatory payload still exceeds live dedicated resources"}))?;
                                minimum_rejected_splits.insert(split.clone());
                                wave_rejected=true;
                                continue;
                            }
                        }
                        if let Some(weights) = weight_bounds.get(split).filter(|w| w.len()==free.len() && w.iter().zip(&free).any(|(n,f)|n>f)) {
                            report.record_trial(&json!({"status":"known_weight_bound","candidate":AdaptiveCandidate{context:maximum,split:split.clone(),mmap:mode.clone(),pipeline:explicit_pipeline},
                                "requiredModelBytes":weights,"physicalFree":free,"pciDevices":devices}))?;
                            wave_rejected = true;
                            weight_rejected_splits.insert(split.clone());
                            continue;
                        }
                        let mut family = Vec::new();
                        for &context in &base_contexts {
                            let pipeline=explicit_pipeline;
                            let c = AdaptiveCandidate{context,split:split.clone(),mmap:mode.clone(),pipeline};
                            if !excluded.iter().any(|r| r.context==c.context && r.split==c.split && r.mmap==c.mmap
                                && (c.pipeline.is_none() || r.pipeline==c.pipeline)) { family.push(c); }
                        }
                        if family.is_empty(){continue;}
                        let history=family.iter().filter(|c|historical_candidate(c)).cloned().collect();
                        let before=environment().await;
                        let outcome=schedule(family,history,if minimum>0 {
                            minimum_history.iter().filter(|(c,_)|&c.split==split).map(|(c,e)|(c.clone(),e.clone())).collect()
                        }else{MinimumProbeHistory::new()}).await?;
                        let after=environment().await;
                        depth_unresolved |= outcome.unresolved;
                        wave_rejected |= outcome.rejected;
                        for (cut,upper) in outcome.capacity_challengers {
                            if cut.len()!=devices.len() || cut.iter().sum::<u32>()!=depth || upper>maximum || upper%alignment!=0 {
                                return Err("incompatible context capacity hint".into());
                            }
                            capacity_hints.entry(cut).and_modify(|old|*old=(*old).max(upper)).or_insert(upper);
                        }
                        if outcome.weight_rejected {
                            weight_rejected_splits.insert(split.clone());
                            if minimum>0 {minimum_rejected_splits.insert(split.clone());}
                        }
                        if outcome.minimum_payload_rejected {minimum_rejected_splits.insert(split.clone());}
                        if minimum>0 {
                            for (c,evidence) in outcome.minimum_attempts {
                                if c.split!=*split || c.mmap!=*mode || c.pipeline!=explicit_pipeline
                                    || c.context<minimum || c.context>maximum || c.context%alignment!=0 {
                                    return Err("incompatible minimum window attempt evidence".into());
                                }
                                if evidence.retry.is_some(){minimum_rejected_splits.insert(c.split.clone());}
                                minimum_history.insert(c,evidence);
                            }
                            for c in outcome.measurements.iter().map(|(c,_)|c)
                                .chain(outcome.finalists.iter().map(|p|&p.candidate))
                                .chain(outcome.standby.iter().map(|p|&p.candidate)) {
                                minimum_history.insert(c.clone(),MinimumProbeEvidence{rejected:false,unresolved:false,retry:None});
                            }
                            for (cut,plan) in outcome.minimum_plan {
                                if cut.len()!=devices.len() || cut.iter().sum::<u32>()!=depth
                                    || plan.weights.len()!=devices.len() || plan.estimated_gpu.len()!=devices.len()
                                    || plan.fixed.as_ref().is_some_and(|v|v.len()!=devices.len()
                                        || v.iter().zip(&plan.weights).any(|(f,w)|f<w)) {
                                    return Err("incompatible minimum context payload evidence".into());
                                }
                                minimum_plan.insert(cut,plan);
                            }
                        }
                        if let Some(p)=outcome.depth_payload {
                            if p.devices!=devices.len() || p.suffix_bytes.len()!=full as usize+1
                                || depth_payload.as_ref().is_some_and(|old|old!=&p){
                                return Err("incompatible native layer payload proof".into());
                            }
                            depth_payload=Some(p);
                        }
                        // All entries are exact split-specific metadata, never
                        // a prediction extrapolated from another placement.
                        for (cut,weights) in outcome.assigned_weights {
                            if cut.len()!=devices.len() || cut.iter().sum::<u32>()!=depth || weights.len()!=devices.len() {
                                return Err("incompatible assigned weight evidence".into());
                            }
                            weight_bounds.insert(cut,weights);
                        }
                        attempted.extend(outcome.compared);
                        for (c,rate) in outcome.measurements {
                            if c.split!=*split || c.mmap!=*mode || !matches_candidate(&rate,&c)
                                || !rate.selection_eligible() || !rate.has_allocation_proof(devices)
                                || !sustained_context_fits(c.context,slots,shape)
                                || (!recommended && !base_contexts.contains(&c.context))
                                || (recommended && (c.context<minimum || c.context>maximum || c.context%alignment!=0))
                                || explicit_pipeline.is_some_and(|v|rate.pipeline_parallelism!=Some(v)) {return Err("incompatible retained performance evidence".into());}
                            if !contexts.contains(&c.context){contexts.push(c.context);}
                            resident_samples.insert((rate.context,rate.split.clone(),rate.load_mode.clone(),rate.pipeline_parallelism));
                            merge_measurement_for_workload(&mut rows,rate,workload);
                        }
                        if !rows.is_empty(){checkpoint(&rows)?;}
                        if outcome.finalists.is_empty() && outcome.standby.is_empty() && outcome.rejected {
                            let (free,_) = resources().await?;
                            if let Some(weights)=retained_split_bound(report,split,devices,&free,true) {weight_bounds.insert(split.clone(),weights);}
                        }
                        for (standby,screen) in outcome.finalists.into_iter().map(|s|(false,s))
                            .chain(outcome.standby.into_iter().map(|s|(true,s))) {
                            let c=&screen.candidate;
                            if &c.split!=split || &c.mmap!=mode || explicit_pipeline.is_some_and(|v|c.pipeline!=Some(v))
                                || c.pipeline.is_some_and(|v|v!=screen.pipeline)
                                || (!recommended && !base_contexts.contains(&c.context))
                                || (recommended && (c.context<minimum || c.context>maximum || c.context%alignment!=0)) {
                                return Err("native feasibility returned incompatible candidate geometry".into());
                            }
                            if !sustained_context_fits(c.context,slots,shape) {
                                report.record_trial(&json!({"status":"sustained_workload_ineligible","candidate":c,"shape":shape,
                                    "reason":"Context cannot hold the complete approved prompt and completion; no sustained server launch"}))?;
                                continue;
                            }
                            if !seen.insert(c.clone()) {continue;}
                            if !contexts.contains(&c.context){contexts.push(c.context);}
                            let conditions=BenchmarkConditions{shape:screen.shape,before:before.clone(),observed_pool:vec![],after:Some(after.clone())};
                            discovered.push(FrontierProof{historical:historical_candidate(c),required:outcome.required.contains(c),standby,conditions,screen});
                        }
                    }
                }
                order_frontier(&mut discovered);
                report.record_trial(&json!({"status":"frontier_discovery_complete","gpuLayers":depth,"splits":wave,
                    "finalists":discovered.iter().filter(|p|!p.standby).count(),"standby":discovered.iter().filter(|p|p.standby).count()}))?;
                let no_proof=discovered.is_empty();
                proofs.extend(discovered);
                let (free,host,now,unresolved) = settle_frontier(&proofs,Some(depth),devices,full,&contexts,workload,stage_policy,
                    explicit_pipeline,&excluded,report,&resident_samples,&mut attempted,&mut weight_bounds,&mut rows,cancelled,
                    &resources,&environment,&mut evaluate,&mut checkpoint).await?;
                depth_unresolved |= unresolved;
                let depth_rows=rows.iter().filter(|r|r.split.iter().sum::<u32>()==depth).cloned().collect::<Vec<_>>();
                let best=adaptive_winner(&depth_rows,devices,full,&contexts,&free,host,workload,stage_policy,explicit_pipeline,&excluded).cloned();
                // Do not terminate on the first verified split when a different
                // cut has a larger estimated local-window member. A hint never
                // admits or rejects an allocation; actual candidates use the
                // same native estimate and retained/real-server path as seeds.
                if recommended {
                    let largest=depth_rows.iter().filter(|r|adaptive_winner(std::slice::from_ref(*r),devices,full,&contexts,&free,host,workload,stage_policy,explicit_pipeline,&excluded).is_some())
                        .map(|r|r.context).max().unwrap_or(0);
                    let next=capacity_hints.iter().filter(|(cut,upper)|!queued.contains(*cut) && **upper>largest
                        && (minimum==0 || minimum_cut_has_work(cut,&free,host,&minimum_history)))
                        .max_by(|a,b|a.1.cmp(b.1).then_with(||b.0.cmp(a.0))).map(|(s,n)|(s.clone(),*n));
                    if let Some((split,upper))=next {
                        push(split.clone(),&mut frontier,&mut queued);
                        report.record_trial(&json!({"status":"context_capacity_challenger","gpuLayers":depth,"split":split,
                            "estimatedUpperContext":upper,"largestVerifiedContext":largest,
                            "reason":"A distinct placement may support a larger context; compare its authorized local window before terminating discovery"}))?;
                        continue;
                    }
                }
                if minimum>0 {
                    let reopened=minimum_rejected_splits.iter().filter(|s|s.iter().sum::<u32>()==depth
                        && minimum_cut_can_reopen(s,&free,host,&minimum_plan,&weight_bounds,&minimum_history)
                        && (best.is_none() || minimum_history.iter().any(|(c,e)|c.split==**s
                            && e.retry.as_ref().is_some_and(|n|n.fits(&free,host))))).cloned().collect::<Vec<_>>();
                    if !reopened.is_empty(){
                        for split in &reopened{minimum_rejected_splits.remove(split);queued.remove(split);push(split.clone(),&mut frontier,&mut queued);}
                        report.record_trial(&json!({"status":"minimum_context_payload_resource_recheck","splits":reopened,"minimumContext":minimum,"physicalFree":free,
                            "reason":"Previously excluded or failed exact geometry has a newly covered requirement"}))?;
                        continue;
                    }
                }
                if best.is_some() {
                    report.record_trial(&json!({"status":"split_frontier_not_expanded","splits":wave,
                        "reason":"Competitive screened alternatives resolved against completed comparison evidence at current resources; no speculative transfer"}))?;
                    break (best,free,host,now);
                }
                if let Some(p)=depth_payload.as_ref().filter(|p|p.excludes(depth,&free)){
                    payload_excluded.insert(depth);
                    report.record_trial(&json!({"status":"placement_depth_weight_exhausted","gpuLayers":depth,
                        "source":"native_layer_payload","requiredPayloadBytes":p.required(depth),"physicalFree":free,"pciDevices":devices,
                        "reason":"Conservative native target-only layer payload exceeds aggregate dedicated memory for every cut; context and allowance are irrelevant"}))?;
                    depth_unresolved=false;
                    break (None,free,host,now);
                }
                if minimum>0 && minimum_depth_exhausted(depth,&free,&minimum_plan) {
                    minimum_excluded_depths.insert(depth);
                    report.record_trial(&json!({"status":"minimum_context_depth_exhausted","gpuLayers":depth,"minimumContext":minimum,"physicalFree":free,"pciDevices":devices,
                        "reason":"Every cut has a validated mandatory model/context payload deficit; no allocation or compute estimate needed"}))?;
                    depth_unresolved=false;
                    break (None,free,host,now);
                }
                if depth_weights_exhausted(depth,&free,&weight_bounds) {
                    report.record_trial(&json!({"status":"placement_depth_weight_exhausted","gpuLayers":depth,
                        "physicalFree":free,"pciDevices":devices,
                        "reason":"Every layer cut has validated assigned model bytes exceeding current dedicated memory; context and allowance are irrelevant"}))?;
                    // Complete weight proof supersedes a missing context
                    // estimate at this depth, never missing inference proof
                    // for a cut whose weights could fit.
                    depth_unresolved=false;
                    break (None,free,host,now);
                }
                let reopened=weight_rejected_splits.iter().filter(|s|
                    weight_bounds.get(*s).is_some_and(|w|!weights_exceed_physical(w,&free))
                    && (minimum==0 || minimum_cut_can_reopen(s,&free,host,&minimum_plan,&weight_bounds,&minimum_history))).cloned().collect::<Vec<_>>();
                if !reopened.is_empty() {
                    for split in &reopened {
                        weight_rejected_splits.remove(split);
                        queued.remove(split);
                        push(split.clone(),&mut frontier,&mut queued);
                    }
                    report.record_trial(&json!({"status":"weight_bound_resource_recheck","splits":reopened,"physicalFree":free,
                        "reason":"Previously rejected assigned weights now fit; recheck the same placements before reducing GPU residency"}))?;
                    continue;
                }
                if recommended {
                    report.record_trial(&json!({"status":"context_window_exhausted","splits":wave,
                        "reason":"No successful candidate in the requested local windows; only existing failure recovery may seek another placement"}))?;
                }
                // Entirely unavailable discovery is not capacity evidence. Try
                // the other seeds in this wave first; never turn it into RAM consent.
                if depth_unresolved && ((no_proof && !wave_rejected) || (!no_proof && !attempted.is_empty() && !rows.iter().any(|r|r.context>=minimum && r.split.iter().sum::<u32>()==depth) && !wave_rejected)){break (None,free,host,now);}
                // No surviving placement at this depth. Only now pay for fresh
                // split discovery; a failed finalist never discards a standby.
                if minimum>0 && !minimum_plan.is_empty() {
                    let mut available=minimum_plan.iter().filter(|(s,_)|s.iter().sum::<u32>()==depth && !queued.contains(*s)
                        && minimum_cut_has_work(s,&free,host,&minimum_history)).collect::<Vec<_>>();
                    available.sort_by_key(|(s,p)|(p.excludes(&free),p.order_key(&free,host),(*s).clone()));
                    for (split,plan) in available {
                        if plan.excludes(&free) {
                            if plan.fixed.as_ref().is_some_and(|v|weights_exceed_physical(v,&free)){minimum_rejected_splits.insert(split.clone());}
                            // Mark only proved unavailable cuts. Metadata-only
                            // compute deficits remain actual discovery candidates.
                            queued.insert(split.clone());
                        } else {push(split.clone(),&mut frontier,&mut queued);}
                    }
                    if !frontier.is_empty(){
                        report.record_trial(&json!({"status":"minimum_context_frontier_ordered","gpuLayers":depth,"minimumContext":minimum,"splits":frontier,"physicalFree":free,
                            "reason":"Explore remaining cuts with room for the mandatory payload, ordered by floor memory estimates"}))?;
                        continue;
                    }
                    // For one/two devices the plan may cover all cuts. All
                    // unproved or missing rows must retain ordinary discovery.
                    let covered=match devices.len(){1=>minimum_plan.contains_key(&vec![depth]),2=>(0..=depth).all(|i|minimum_plan.contains_key(&vec![i,depth-i])),_=>false};
                    if covered {break (None,free,host,now);}
                }
                for split in wave {
                    let mut neighbors=split_neighbors(&split);
                    if let Some(weights)=weight_bounds.get(&split).cloned().or_else(||retained_split_bound(report,&split,devices,&free,false)) {
                        neighbors.sort_by_key(|n|{
                            let from=n.iter().zip(&split).position(|(a,b)|a<b).unwrap_or(0);
                            let to=n.iter().zip(&split).position(|(a,b)|a>b).unwrap_or(0);
                            (std::cmp::Reverse(weights[from].saturating_sub(free[from])),std::cmp::Reverse(free[to].saturating_sub(weights[to])))
                        });
                    }
                    for n in neighbors {
                        if minimum==0 || minimum_cut_has_work(&n,&free,host,&minimum_history){push(n,&mut frontier,&mut queued);}
                    }
                }
                if frontier.is_empty() {break (None,free,host,now);}
                report.record_trial(&json!({"status":"split_neighbor_refinement","gpuLayers":depth,"neighbors":frontier,
                    "reason":"No currently verified placement after screened alternatives; seek fresh proof for adjacent assignments"}))?;
            };
            if let Some(p)=&depth_payload{
                let mut reopened:Vec<_>=payload_excluded.iter().copied().filter(|d|!p.excludes(*d,&free)
                    && (minimum==0 || minimum_depth_has_work(*d,&free,host,&minimum_plan,&weight_bounds,&minimum_history))).collect();
                if !reopened.is_empty(){
                    reopened.sort_unstable_by(|a,b|b.cmp(a));
                    for d in &reopened{payload_excluded.remove(d);}
                    previous_depth_winner=None;
                    report.record_trial(&json!({"status":"depth_payload_resource_recheck","gpuLayers":reopened,
                        "physicalFree":free,"reason":"Post-worker dedicated resources reopened higher-residency payload; revisit before selection"}))?;
                    if depth_best.is_some(){depths.push_front(depth);}
                    for d in reopened.into_iter().rev(){if minimum>0 {depths.retain(|n|*n!=d);} depths.push_front(d);}
                    continue;
                }
            }
            if minimum>0 {
                let mut reopened=minimum_rejected_splits.iter().filter(|s|s.iter().sum::<u32>()>depth
                    && minimum_cut_can_reopen(s,&free,host,&minimum_plan,&weight_bounds,&minimum_history)).cloned().collect::<Vec<_>>();
                if !reopened.is_empty(){
                    let mut levels=reopened.iter().map(|s|s.iter().sum::<u32>()).collect::<Vec<_>>();
                    levels.sort_unstable_by(|a,b|b.cmp(a));levels.dedup();
                    for split in reopened.drain(..){minimum_rejected_splits.remove(&split);}
                    for d in &levels{minimum_excluded_depths.remove(d);}
                    previous_depth_winner=None;
                    depths.push_front(depth);
                    report.record_trial(&json!({"status":"minimum_context_depth_resource_recheck","gpuLayers":levels,"minimumContext":minimum,"physicalFree":free,
                        "reason":"A higher-residency cut's mandatory floor payload now fits; reconsider before selecting lower residency"}))?;
                    for d in levels.into_iter().rev(){depths.retain(|n|*n!=d);depths.push_front(d);}
                    continue;
                }
            }
            if depth==full {
                if depth_best.is_some(){break;}
                if depth_unresolved {
                    return Err("Full-GPU feasibility is unresolved; insufficient capacity is not proven and RAM offload is not authorized by this result".into());
                }
                report.update(|a|a.full_scan_failed=true);
                if policy=="off"{break;}
                report.record_trial(&json!({"status":"authorized_ram_transition","policy":base_policy,"gpuLayers":full,
                    "directEntry":false,"fullGpuVerified":false,"fullGpuUnresolved":false,
                    "physicalFree":free,"reason":"Full-GPU discovery resolved without a feasible placement; explicit RAM policy permits the existing lower-residency search"}))?;
                report.status("calibrating_ram");
            }
            if depth<full {
                if let Some(best)=depth_best {
                    if base_policy=="light"{break;}
                    if let Some(previous)=previous_depth_winner.as_ref() {
                        let pair=[previous.clone(),best.clone()];
                        if adaptive_winner(&pair,devices,full,&contexts,&free,host,workload,policy,explicit_pipeline,&excluded)
                            .is_some_and(|r|r.split.iter().sum::<u32>()!=depth) {
                            report.record_trial(&json!({"status":"ram_depth_frontier_not_expanded","gpuLayers":depth,
                                "reason":"lower GPU residency did not improve observed workload ranking"}))?;
                            break;
                        }
                    }
                    previous_depth_winner=Some(best);
                }
            }
        }
        // Only comparable, competitive finalists merit another full sample.
        // When a repeat has changed conditions or failed to add comparable
        // evidence, do not keep retrying that candidate indefinitely.
        // Retained comparisons, including close confirmations, are completed
        // by their owning worker. Never reload weights for their variance.
        let mut repeat_blocked:HashSet<_>=rows.iter().filter(|r|resident_samples.contains(&(r.context,r.split.clone(),r.load_mode.clone(),r.pipeline_parallelism)))
            .map(measurement_key).collect();
        loop {
            check_cancelled(cancelled)?;
            let (free,host,now,_) = settle_frontier(&proofs,None,devices,full,&contexts,workload,policy,explicit_pipeline,
                &excluded,report,&resident_samples,&mut attempted,&mut weight_bounds,&mut rows,cancelled,
                &resources,&environment,&mut evaluate,&mut checkpoint).await?;
            let leader=adaptive_winner(&rows,devices,full,&contexts,&free,host,workload,policy,explicit_pipeline,&excluded)
                .ok_or_else(||if requested_minimum>0 {format!("No verified placement meets the requested minimum of {requested_minimum} total tokens within the explored context windows")}else{"No verified placement passed current allocation and inference requirements".into()})?.clone();
            let leader_key=measurement_key(&leader);
            let leader_depth=leader.split.iter().sum::<u32>();
            let mut variance_history=rows.clone();
            if requested {if let Some(p)=prior {variance_history.extend(p.rows.iter().cloned());}}
            let rival=rows.iter().filter(|r|measurement_key(r)!=leader_key
                && (r.split.iter().sum::<u32>()==full)==(leader_depth==full)
                && (base_policy!="light" || r.split.iter().sum::<u32>()==leader_depth)
                && !repeat_blocked.contains(&measurement_key(r))
                && (r.context!=leader.context || r.split!=leader.split || r.load_mode!=leader.load_mode || r.pipeline_parallelism!=leader.pipeline_parallelism))
                .filter_map(|r|adaptive_winner(std::slice::from_ref(r),devices,full,&contexts,&free,host,workload,policy,explicit_pipeline,&excluded))
                .filter(|r|finalist_needs_repeat(&leader,r,&variance_history,workload,&now))
                .min_by(|a,b|workload_seconds(a,workload).total_cmp(&workload_seconds(b,workload))).cloned();
            let Some(rival)=rival else{
                let row=qualify_selection(&mut rows,&leader);
                report.record_trial(&json!({"status":"finalist_selected","rate":row,
                    "reason":"no remaining comparable variance evidence requiring another competitive sample"}))?;
                *report.recovery_evidence.lock().map_err(|_|"recovery evidence lock failed")?=Some(RecoveryEvidence{
                    scope,rows:rows.clone(),proofs,attempted,resident_samples,weight_bounds,minimum_plan,minimum_history,
                    minimum_rejected_splits,minimum_excluded_depths,depth_payload,payload_excluded,
                    metadata:HashMap::new(),context_correction:vec![],
                });
                return Ok(SearchSelection{row,rows,reused:false});
            };
            let repeated=if repeat_blocked.contains(&leader_key) || rival.sample_pairs.len()<leader.sample_pairs.len(){rival}else{leader};
            let key=measurement_key(&repeated);
            let Some(mode)=repeated.load_mode.clone() else{repeat_blocked.insert(key);continue;};
            let c=AdaptiveCandidate{context:repeated.context,split:repeated.split.clone(),mmap:mode,pipeline:repeated.pipeline_parallelism};
            report.record_trial(&json!({"status":"finalist_repeat","candidate":c,"samples":repeated.samples,
                "reason":"observed comparable variance or missing variance evidence could reverse current ranking"}))?;
            match evaluate(c.clone(),free,host,historical_candidate(&c)).await? {
                TrialOutcome::Verified(rate)=>{
                    let comparable=measurement_key(&rate)==key && rate.conditions.as_ref().zip(repeated.conditions.as_ref())
                        .is_some_and(|(a,b)|a.comparable_variance(b));
                    merge_measurement_for_workload(&mut rows,rate,workload);checkpoint(&rows)?;
                    if !comparable || !rows.iter().any(|r|measurement_key(r)==key && r.samples>repeated.samples){
                        repeat_blocked.insert(key);
                        report.record_trial(&json!({"status":"finalist_repeat_incomparable","candidate":c,
                            "reason":"repeat did not add comparable evidence; retain observation separately"}))?;
                    }
                }
                TrialOutcome::Failed{oom}=>{
                    repeat_blocked.insert(key);
                    if oom {excluded.push(c.clone());}
                    report.record_trial(&json!({"status":"finalist_repeat_failed","candidate":c,"allocationOom":oom}))?;
                }
                TrialOutcome::WeightBound(weights)=>{
                    repeat_blocked.insert(key);excluded.push(c.clone());weight_bounds.insert(c.split.clone(),weights.clone());
                    report.record_trial(&json!({"status":"finalist_repeat_weight_bound","candidate":c,"requiredModelBytes":weights}))?;
                }
            }
        }
    }

    async fn evaluate_candidate<M,MF,A,AF>(c:&AdaptiveCandidate,names:&[String],free:Vec<u64>,host:Option<u64>,historical:bool,
        shape:[u32;2],workload:[u32;2],report:&AttemptHandle,cancelled:&impl Fn()->bool,metadata:M,allocate:A)->Result<TrialOutcome,String>
    where M:Fn(AdaptiveCandidate)->MF, MF:std::future::Future<Output=Result<Vec<ContextMemoryRow>,String>>,
        A:FnOnce()->AF,AF:std::future::Future<Output=(Result<Measurement,String>,TrialTiming)> {
        let estimated=match metadata(c.clone()).await {
            Ok(rows)=>Ok(rows),
            Err(err) if !cancelled() && !err.contains("did not exit") && c.pipeline!=Some(false)=>{
                report.record_trial(&json!({"status":"metadata_fallback","candidate":c,"reason":err}))?;
                let mut fallback=c.clone();fallback.pipeline=Some(false);
                metadata(fallback).await
            }
            Err(err)=>Err(err),
        };
        let estimated=match estimated {
            Ok(rows)=>rows,
            Err(err)=>{
                report.record_trial(&json!({"status":"metadata_unavailable","candidate":c,"reason":err}))?;
                if cancelled() || err.contains("did not exit"){return Err(err);}
                report.update(|a|a.trials.push(Trial::measured(&c.split,"failed",Some(err),TrialClock::new().finish(false))));
                return Ok(TrialOutcome::Failed{oom:false});
            }
        };
        let required=|name:&str|estimated.iter().find(|r|r.name==name).and_then(ContextMemoryRow::resident_total_bytes);
        let mut budget=Vec::new();
        for (i,name) in names.iter().enumerate(){
            budget.push(FitBudget{split:c.split.clone(),device:i as u32,used_bytes:required(name).ok_or("missing GPU memory estimate")?,available_bytes:free[i],reserve_bytes:0});
        }
        let host_required=required("Host").ok_or("missing host estimate")?;
        // The native worker constructs the assigned tensors without allocating
        // them; this is a physical weight lower bound, not a KV/compute estimate.
        // Historical candidates cannot bypass it: Windows may otherwise allocate
        // GPU-addressable shared system memory and starve an active resident.
        // Historical candidates that fit this bound still get real validation.
        if names.iter().zip(&free).any(|(name,&f)|estimated.iter().find(|r|&r.name==name).is_some_and(|r|r.model>f)) {
            report.record_trial(&json!({"status":"weight_bytes_exceed_physical_free","candidate":c,"estimated":estimated,"physicalFree":free,"historical":historical}))?;
            return Ok(TrialOutcome::WeightBound(names.iter().map(|name|estimated.iter().find(|r|&r.name==name).unwrap().model).collect()));
        }
        report.record_trial(&json!({"status":"allocation_pending","candidate":c,"estimated":estimated,"budget":budget,"hostRequired":host_required,"hostAvailable":host,"shape":shape}))?;
        report.update(|a|{a.budget=budget;a.physical_free=free.clone();});
        let (result,timing)=allocate().await;
        match result {
            Ok(mut m)=>{
                let model_matches=|name:&str,actual:f64|estimated.iter().find(|r|r.name==name).is_some_and(|r|(actual-r.model as f64/1048576.).abs()<=0.02);
                let verified=m.geometry_verified && m.rate.has_allocation_proof(&m.rate.allocation_pci) && m.rate.samples==1 && m.rate.sample_pairs.len()==1 && m.rate.valid_samples() && m.rate.context==c.context && m.rate.split==c.split
                    && c.pipeline.is_none_or(|p|m.rate.pipeline_parallelism==Some(p))
                    && m.rate.pipeline_parallelism.is_some()
                    && model_matches("Host",m.host_mib) && m.rate.gpu_model_mib.len()==names.len()
                    && names.iter().zip(&m.rate.gpu_model_mib).all(|(name,&actual)|model_matches(name,actual))
                    && m.host_buffer_bytes.is_some()
                    && estimated.iter().find(|r|r.name=="Host").is_some_and(|r|r.file_backed_model_bytes==m.rate.file_backed_model_bytes);
                if verified {
                    m.rate.host_required_bytes=m.host_buffer_bytes;
                    m.rate.load_mode=Some(c.mmap.clone());
                }
                report.record_trial(&json!({"status":if verified{"verified"}else{"incompatible_geometry"},"candidate":c,"rate":m.rate,"promptHash":m.prompt_hash,"shape":shape,"notes":m.allocation_notes,"timing":timing,"expected":estimated,"actualHostMiB":m.host_mib,"workloadSeconds":workload_seconds(&m.rate,workload)}))?;
                report.update(|a|a.trials.push(Trial::measured(&c.split,if verified {"measured"}else{"incompatible"},Some(m.allocation_notes),timing)));
                Ok(if verified {TrialOutcome::Verified(m.rate)}else{TrialOutcome::Failed{oom:false}})
            }
            Err(err)=>{
                let oom=err.to_ascii_lowercase().contains("out of memory") || err.contains("failed to allocate") || err.contains("Actual GPU allocation exceeds pre-load dedicated VRAM");
                report.record_trial(&json!({"status":"failed","candidate":c,"reason":err,"timing":timing,"shape":shape,"estimated":estimated,"physicalFree":free,"hostAvailable":host}))?;
                report.update(|a|a.trials.push(Trial::measured(&c.split,"failed",Some(err.clone()),timing)));
                if cancelled() || err.contains("did not exit"){return Err(err);}
                Ok(TrialOutcome::Failed{oom})
            }
        }
    }

    #[cfg(test)]
    mod candidate_flow_tests {
        use super::*;
        use std::sync::Mutex;
        const GIB:u64=1024*1024*1024;
        const DEVICES:[PciId;2]=[(0,1,0,0),(0,17,0,0)];
        include!("placement_management/frontier_tests.rs");
        // Mock the retained screening boundary with complete synthetic proof.
        // Sustained measurements remain independently supplied by evaluate.
        fn screened_fixture(candidate:AdaptiveCandidate)->ScreenedCandidate {
            ScreenedCandidate {
                pipeline:candidate.pipeline.unwrap_or(false),draft_pipeline:None,
                batch:[512,512],shape:[1024,16],prefill_seconds:2.048,decode_seconds:0.32,
                gpu_bytes:vec![GIB;candidate.split.len()],host_bytes:GIB,candidate,
            }
        }
        fn completion(shape:[u32;2],prefill:f64,decode:f64)->Value {
            json!({"timings":{"prompt_n":shape[0],"predicted_n":shape[1],"cache_n":0,
                "prompt_per_second":prefill,"predicted_per_second":decode},"tokens":vec![42;shape[1] as usize]})
        }
        fn single_rate(c:&AdaptiveCandidate,free:&[u64],decode:f64,id:String,env:BenchmarkEnvironment)->Rate {
            let conditions=BenchmarkConditions{shape:INTERACTIVE_SHAPE,before:env.clone(),observed_pool:vec![env.pool.clone()],after:Some(env)};
            Rate{context:c.context,split:c.split.clone(),prefill_tps:500.,decode_tps:decode,samples:1,
                sample_pairs:vec![BenchmarkSample{id,prefill_tps:500.,decode_tps:decode,conditions:conditions.clone()}],qualified:false,conditions:Some(conditions),
                memory:free.iter().map(|&n|ObservedVram{start_free_bytes:n,min_free_bytes:n-GIB,reserve_bytes:0}).collect(),
                pipeline_parallelism:c.pipeline.or(Some(false)),host_model_mib:Some(1024.),file_backed_model_bytes:None,gpu_model_mib:vec![1024.,1024.],allocation_pci:DEVICES.to_vec(),
                allocated_gpu_mib_lower_bound:vec![1024.,1024.],load_mode:Some(c.mmap.clone()),host_required_bytes:Some(GIB)}
        }
        #[tokio::test]
        async fn heretic_default_off_discovery_precedes_workload_eligible_sustained_finalists() {
            let dir=tempfile::tempdir().unwrap();
            let report=AttemptHandle::start(dir.path(),"heretic-flow");
            let base=[15,10];let free=vec![16*GIB,9097*1048576];let host=Some(32*GIB);
            let seeds=[crate::model_profiles::PlacementSeed{context:143360,tensor_split:vec![0.6,0.4],mmap:false}];
            let contexts=adaptive_contexts(8192,true,1048576,1,&seeds,0);
            assert_eq!(contexts[0],1048576);
            assert!(contexts.contains(&143360));
            assert!(contexts.contains(&512));
            assert!(!contexts.contains(&256));
            let events=Mutex::new(Vec::<String>::new());
            let result=run_candidate_flow(SearchInput{requested_minimum:0,baseline:&base,native_proportional:None,devices:&DEVICES,contexts,seeds:&seeds,mode:"none".into(),
                explicit_pipeline:Some(false),recommended:true,policy:"off",slots:1,workload:[1024,1024],prior:None,requested:false,initial_free:free.clone(),initial_host:host,rejected:&[],recheck:&[]},
                &report,&||false,||async{Ok((free.clone(),host))},||async{BenchmarkEnvironment::default()},
                |c,history,_minimum_history|{let events=&events;async move{
                    if c[0].split!=base{return Ok(DiscoveryOutcome{rejected:true,..Default::default()});}
                    assert!(c.iter().any(|c|c.pipeline==Some(false) && c.context==1048576));
                    assert!(c.iter().any(|c|c.pipeline==Some(false) && c.context==143360));
                    assert!(c.iter().all(|c|c.pipeline==Some(false) && c.mmap=="none"));
                    assert!(history.iter().any(|c|c.context==143360));
                    events.lock().unwrap().push("schedule".into());
                    let finalists=[(143360,Some(false)),(118784,Some(false)),(65536,Some(false)),(256,Some(false))]
                        .map(|(context,pipeline)|screened_fixture(AdaptiveCandidate{context,split:base.to_vec(),mmap:"none".into(),pipeline})).to_vec();
                    Ok(DiscoveryOutcome{finalists,unresolved:true,rejected:true,..Default::default()})
                }},|c,f,_,_|{let events=&events;async move{
                    assert_ne!(c.context,256,"a 256-token context cannot hold the full 256/64 sample");
                    assert!(matches!(c.context,143360|118784|65536));
                    events.lock().unwrap().push(format!("evaluate:{}:{:?}",c.context,c.pipeline));
                    let decode=if c.context==143360{60.}else if c.context==118784{58.}else{55.};
                    Ok(TrialOutcome::Verified(single_rate(&c,&f,decode,format!("heretic-{}-{:?}",c.context,c.pipeline),BenchmarkEnvironment::default())))
                }}, |_|Ok(())).await.unwrap();
            let events=events.lock().unwrap();
            assert_eq!(events.iter().filter(|e|*e=="schedule").count(),1);
            assert_eq!(events[0],"schedule");
            assert_eq!(events.iter().filter(|e|e.starts_with("evaluate:")).count(),3,"events: {events:?}");
            assert!(events.iter().any(|e|e=="evaluate:118784:Some(false)"));
            assert!(events.iter().any(|e|e=="evaluate:143360:Some(false)"));
            assert!(events.iter().any(|e|e=="evaluate:65536:Some(false)"));
            assert!(!events.iter().any(|e|e.starts_with("evaluate:256")));
            assert_eq!(result.row.context,143360);
            let journal=std::fs::read_to_string(report.archive_dir().join("trials.jsonl")).unwrap();
            assert!(journal.contains("sustained_workload_ineligible"));
        }

        #[tokio::test]
        async fn recommended_minimum_excludes_fast_small_cached_rows_and_preserves_history() {
            let dir=tempfile::tempdir().unwrap();
            let report=AttemptHandle::start(dir.path(),"recommended-minimum");
            let base=[2,1];
            let free=vec![16*GIB,10*GIB];
            let host=Some(16*GIB);
            let cand=|context|AdaptiveCandidate{context,split:base.to_vec(),mmap:"none".into(),pipeline:Some(false)};
            let env=BenchmarkEnvironment::default();
            let mut fast=single_rate(&cand(2048),&free,100., "small".into(),env.clone());
            fast.qualified=true;
            let prior=Profile{searched_min_context:0,schema:3,key:"a".repeat(64),full_layers:3,searched_free:free.clone(),
                searched_policy:Some("capacity-v2:off".into()),prompt_tokens:256,generated_tokens:64,rows:vec![fast],expanded:true,observed_at:0,calibration_seconds:None};
            let result=run_candidate_flow(SearchInput{requested_minimum:32768,baseline:&base,native_proportional:None,devices:&DEVICES,
                contexts:vec![65536,32768,2048],seeds:&[],mode:"none".into(),explicit_pipeline:Some(false),
                recommended:true,policy:"off",slots:1,workload:INTERACTIVE_SHAPE,prior:Some(&prior),requested:false,
                initial_free:free.clone(),initial_host:host,rejected:&[],recheck:&[]},
                &report,&||false,||async{Ok((free.clone(),host))},||async{BenchmarkEnvironment::default()},
                |family,_,_minimum_history|async move{
                    assert!(family.iter().all(|c|c.context>=32768));
                    let c=AdaptiveCandidate{context:49152,..family[0].clone()};
                    let mut out=DiscoveryOutcome::default();
                    if c.split==base {out.measurements.push((c.clone(),single_rate(&c,&[16*GIB,10*GIB],65.,"eligible".into(),BenchmarkEnvironment::default())));}
                    Ok(out)
                },|_,_,_,_|async{panic!("retained complete sample should be reused")},|_|Ok(())).await.unwrap();
            assert!(!result.reused);
            assert_eq!(result.row.context,49152);
            assert!(result.rows.iter().any(|r|r.context==2048 && !r.qualified));
        }

        #[test]
        fn minimum_floor_payload_is_not_a_compute_estimate(){
            let names=vec!["CUDA0".into(),"CUDA1".into()];
            let rows=vec![
                ContextMemoryRow{name:"CUDA0".into(),model:4*GIB,context:GIB,compute:2*GIB,file_backed_lookup_bytes:None,file_backed_model_bytes:None},
                ContextMemoryRow{name:"CUDA1".into(),model:2*GIB,context:GIB,compute:2*GIB,file_backed_lookup_bytes:None,file_backed_model_bytes:None},
                ContextMemoryRow{name:"Host".into(),model:GIB,context:GIB,compute:GIB,file_backed_lookup_bytes:None,file_backed_model_bytes:None}];
            let exact=MinimumCutMemory::from_rows(&rows,&names,true).unwrap();
            let estimate=MinimumCutMemory::from_rows(&rows,&names,false).unwrap();
            assert!(exact.excludes(&[4*GIB,4*GIB]));
            assert!(!estimate.excludes(&[4*GIB,4*GIB]));
            assert!(!exact.excludes(&[5*GIB,4*GIB]),"compute prediction alone must not exclude");
            assert!(exact.order_key(&[5*GIB,4*GIB],Some(8*GIB)).0>0);
            assert!(MinimumCutMemory::from_rows(&rows[..2],&names,true).is_none());
            let partial=HashMap::from([(vec![1,1],exact)]);
            assert!(!minimum_depth_exhausted(2,&[4*GIB,4*GIB],&partial),"missing cuts are not proof");
        }

        #[tokio::test]
        async fn explicit_floor_plans_lower_residency_before_allocating_impossible_cuts(){
            let dir=tempfile::tempdir().unwrap();
            let report=AttemptHandle::start(dir.path(),"minimum-floor-planning");
            let base=[3,2];let free=vec![8*GIB,8*GIB];let host=Some(16*GIB);
            for policy in ["off","light"] {
                let calls=Mutex::new(Vec::new());
                let result=run_candidate_flow(SearchInput{requested_minimum:32768,baseline:&base,native_proportional:None,devices:&DEVICES,contexts:vec![131072,32768],
                    seeds:&[],mode:"none".into(),explicit_pipeline:Some(false),recommended:true,policy,slots:1,workload:INTERACTIVE_SHAPE,
                    prior:None,requested:false,initial_free:free.clone(),initial_host:host,rejected:&[],recheck:&[]},
                    &report,&||false,||async{Ok((free.clone(),host))},||async{BenchmarkEnvironment::default()},
                    |family,_,_minimum_history|{let calls=&calls;async move{
                        let c=&family[0];let depth=c.split.iter().sum::<u32>();calls.lock().unwrap().push(depth);
                        assert!(family.iter().all(|c|c.context>=32768));
                        if depth>=4 {
                            let minimum_plan=(0..=depth).map(|i|(vec![i,depth-i],MinimumCutMemory{
                                weights:vec![7*GIB,7*GIB],fixed:Some(vec![9*GIB,9*GIB]),estimated_gpu:vec![10*GIB,10*GIB],estimated_host:GIB})).collect();
                            return Ok(DiscoveryOutcome{minimum_plan,minimum_payload_rejected:true,rejected:true,..Default::default()});
                        }
                        assert_eq!(depth,3);
                        let candidate=AdaptiveCandidate{context:49152,..c.clone()};
                        Ok(DiscoveryOutcome{finalists:vec![screened_fixture(candidate)],..Default::default()})
                    }},|c,f,_,_|async move{
                        assert_eq!(policy,"light");
                        assert_eq!(c.context,49152);
                        Ok(TrialOutcome::Verified(single_rate(&c,&f,60.,format!("minimum-{:?}",c.split),BenchmarkEnvironment::default())))
                    }, |_|Ok(())).await;
                if policy=="off" {assert!(result.is_err());assert_eq!(*calls.lock().unwrap(),vec![5]);}
                else {assert_eq!(result.unwrap().row.context,49152);
                    assert_eq!(calls.lock().unwrap().iter().filter(|&&d|d==5).count(),1);
                    assert_eq!(calls.lock().unwrap().iter().filter(|&&d|d==4).count(),1);}
            }
        }

        #[test]
        fn minimum_retry_evidence_requires_newly_covered_candidate_requirement(){
            let c=AdaptiveCandidate{context:32768,split:vec![23,13],mmap:"none".into(),pipeline:Some(false)};
            let need=MinimumRetryNeed{gpu:vec![15*GIB,9*GIB],host:Some(8*GIB),measured:true};
            let before=[14*GIB,10*GIB];
            let mut history=MinimumProbeHistory::new();
            history.insert(c.clone(),MinimumProbeEvidence{rejected:true,unresolved:false,retry:need.clone().after_failure(&before,Some(16*GIB))});
            assert!(!minimum_cut_has_work(&c.split,&[14*GIB+GIB/2,10*GIB],Some(16*GIB),&history));
            assert!(!minimum_cut_has_work(&c.split,&[16*GIB,10*GIB],Some(7*GIB),&history));
            assert!(minimum_cut_has_work(&c.split,&[15*GIB,10*GIB],Some(16*GIB),&history));
            assert!(need.after_failure(&[16*GIB,10*GIB],Some(16*GIB)).is_none());
            history.insert(c.clone(),MinimumProbeEvidence{rejected:false,unresolved:false,retry:None});
            assert!(!minimum_cut_has_work(&c.split,&[16*GIB,10*GIB],Some(16*GIB),&history));
            assert!(minimum_cut_has_work(&[22,14],&[16*GIB,10*GIB],Some(16*GIB),&history));
        }

        #[tokio::test]
        async fn minimum_reopened_depth_reuses_completed_window_and_does_not_reprobe_oom(){
            let dir=tempfile::tempdir().unwrap();
            let report=AttemptHandle::start(dir.path(),"minimum-recheck");
            let base=[3,2];let low=vec![8*GIB,8*GIB];let high=vec![10*GIB,10*GIB];let host=Some(16*GIB);
            let recovered=std::sync::atomic::AtomicBool::new(false);
            let calls=Mutex::new(Vec::<Vec<u32>>::new());
            let actual_ooms=Mutex::new(Vec::<Vec<u32>>::new());
            let result=run_candidate_flow(SearchInput{requested_minimum:32768,baseline:&base,native_proportional:None,devices:&DEVICES,contexts:vec![131072,32768],
                seeds:&[],mode:"none".into(),explicit_pipeline:Some(false),recommended:true,policy:"light",slots:1,workload:INTERACTIVE_SHAPE,
                prior:None,requested:false,initial_free:low.clone(),initial_host:host,rejected:&[],recheck:&[]},
                &report,&||false,||async{Ok((if recovered.load(std::sync::atomic::Ordering::Relaxed){high.clone()}else{low.clone()},host))},
                ||async{BenchmarkEnvironment::default()},
                |family,_,history|{let calls=&calls;let actual_ooms=&actual_ooms;let recovered=&recovered;let high=&high;async move{
                    let c=AdaptiveCandidate{context:32768,..family[0].clone()};
                    let depth=c.split.iter().sum::<u32>();calls.lock().unwrap().push(c.split.clone());
                    assert!(history.is_empty(),"a consumed window must not be rescheduled");
                    if depth>=4 {
                        let minimum_plan=(0..=depth).map(|i|(vec![i,depth-i],MinimumCutMemory{
                            weights:vec![7*GIB,7*GIB],
                            fixed:Some(if depth==5{vec![12*GIB,12*GIB]}else if i==2{vec![9*GIB,9*GIB]}else{vec![12*GIB,12*GIB]}),
                            estimated_gpu:vec![11*GIB,11*GIB],estimated_host:GIB})).collect();
                        if depth==4 && c.split==[2,2] && recovered.load(std::sync::atomic::Ordering::Relaxed) {
                            actual_ooms.lock().unwrap().push(c.split.clone());
                            return Ok(DiscoveryOutcome{minimum_plan,minimum_attempts:HashMap::from([(c,MinimumProbeEvidence{rejected:true,unresolved:false,retry:None})]),rejected:true,..Default::default()});
                        }
                        return Ok(DiscoveryOutcome{minimum_plan,minimum_payload_rejected:true,rejected:true,..Default::default()});
                    }
                    assert_eq!(depth,3);
                    recovered.store(true,std::sync::atomic::Ordering::Relaxed);
                    let rate=single_rate(&c,high,60.,format!("minimum-recheck-{:?}",c.split),BenchmarkEnvironment::default());
                    Ok(DiscoveryOutcome{measurements:vec![(c,rate)],..Default::default()})
                }},|_,_,_,_|async{panic!("retained sample already available")}, |_|Ok(())).await.unwrap();
            assert_eq!(result.row.context,32768);
            assert_eq!(result.row.split.iter().sum::<u32>(),3);
            let calls=calls.lock().unwrap();
            let measured= calls.iter().filter(|s|s.iter().sum::<u32>()==3).collect::<Vec<_>>();
            assert!(!measured.is_empty());
            assert_eq!(measured.len(),measured.iter().collect::<HashSet<_>>().len(),"same lower-residency split reloaded: {calls:?}");
            assert_eq!(*actual_ooms.lock().unwrap(),vec![vec![2,2]],"failed reopened cut repeated: {calls:?}");
            let journal=std::fs::read_to_string(report.archive_dir().join("trials.jsonl")).unwrap();
            assert!(journal.contains("minimum_context_depth_resource_recheck"));
            assert!(journal.contains("minimum_context_window_evidence_reused"));
        }

        #[tokio::test]
        async fn minimum_quantified_failure_reopens_once_when_full_allocation_fits(){
            let dir=tempfile::tempdir().unwrap();
            let report=AttemptHandle::start(dir.path(),"minimum-real-recovery");
            let base=[2,1];let low=vec![8*GIB,8*GIB];let high=vec![10*GIB,10*GIB];let host=Some(16*GIB);
            let recovered=std::sync::atomic::AtomicBool::new(false);
            let failed=std::sync::atomic::AtomicBool::new(false);
            let recovered_attempts=std::sync::atomic::AtomicUsize::new(0);
            let result=run_candidate_flow(SearchInput{requested_minimum:32768,baseline:&base,native_proportional:None,devices:&DEVICES,contexts:vec![65536,32768],
                seeds:&[],mode:"none".into(),explicit_pipeline:Some(false),recommended:true,policy:"light",slots:1,workload:INTERACTIVE_SHAPE,
                prior:None,requested:false,initial_free:low.clone(),initial_host:host,rejected:&[],recheck:&[]},
                &report,&||false,||async{Ok((if recovered.load(std::sync::atomic::Ordering::Relaxed){high.clone()}else{low.clone()},host))},
                ||async{BenchmarkEnvironment::default()},
                |family,_,history|{let recovered=&recovered;let failed=&failed;let high=&high;let low=&low;let attempts=&recovered_attempts;async move{
                    let c=AdaptiveCandidate{context:32768,..family[0].clone()};
                    let depth=c.split.iter().sum::<u32>();
                    if depth==3 {
                        let minimum_plan=(0..=3).map(|i|(vec![i,3-i],MinimumCutMemory{
                            weights:vec![7*GIB,7*GIB],
                            fixed:Some(if i==2{vec![8*GIB,8*GIB]}else{vec![12*GIB,12*GIB]}),
                            estimated_gpu:vec![10*GIB,10*GIB],estimated_host:GIB})).collect();
                        if c.split!=base {return Ok(DiscoveryOutcome{minimum_plan,minimum_payload_rejected:true,rejected:true,..Default::default()});}
                        if !failed.swap(true,std::sync::atomic::Ordering::Relaxed) {
                            let retry=MinimumRetryNeed{gpu:vec![10*GIB,10*GIB],host:Some(GIB),measured:true}.after_failure(low,host);
                            return Ok(DiscoveryOutcome{minimum_plan,minimum_attempts:HashMap::from([(c,MinimumProbeEvidence{rejected:true,unresolved:false,retry})]),rejected:true,..Default::default()});
                        }
                        assert!(history.get(&c).and_then(|e|e.retry.as_ref()).is_some_and(|n|n.measured && n.fits(high,host)));
                        attempts.fetch_add(1,std::sync::atomic::Ordering::Relaxed);
                    }else{
                        recovered.store(true,std::sync::atomic::Ordering::Relaxed);
                    }
                    let rate=single_rate(&c,high,60.,format!("minimum-recovery-{:?}",c.split),BenchmarkEnvironment::default());
                    Ok(DiscoveryOutcome{measurements:vec![(c,rate)],..Default::default()})
                }},|_,_,_,_|async{panic!("retained sample already available")}, |_|Ok(())).await.unwrap();
            assert_eq!(result.row.split,base);
            assert_eq!(recovered_attempts.load(std::sync::atomic::Ordering::Relaxed),1);
        }

        #[tokio::test]
        async fn final_recovery_uses_saved_alternative_even_when_free_memory_increases() {
            let dir=tempfile::tempdir().unwrap();
            let report=AttemptHandle::start(dir.path(),"final-alternative");
            let base=[3,2];let low=vec![8*GIB,8*GIB];let high=vec![10*GIB,10*GIB];let host=Some(16*GIB);
            let candidate=|context|AdaptiveCandidate{context,split:vec![2,2],mmap:"none".into(),pipeline:Some(false)};
            let winner=candidate(37888);
            let mut first=single_rate(&winner,&low,70.,"winner".into(),BenchmarkEnvironment::default());first.qualified=true;
            let other=single_rate(&candidate(32768),&low,60.,"alternative".into(),BenchmarkEnvironment::default());
            let small=single_rate(&candidate(2048),&low,200.,"below-floor".into(),BenchmarkEnvironment::default());
            let prior=Profile{searched_min_context:32768,schema:3,key:"a".repeat(64),full_layers:5,searched_free:low,
                searched_policy:Some("capacity-v4-minimum:light".into()),prompt_tokens:1024,generated_tokens:1024,
                rows:vec![first,other,small],expanded:true,observed_at:0,calibration_seconds:None};
            let result=run_candidate_flow(SearchInput{requested_minimum:32768,baseline:&base,native_proportional:None,devices:&DEVICES,
                contexts:vec![65536,32768,37888,2048],seeds:&[],mode:"none".into(),explicit_pipeline:Some(false),
                recommended:true,policy:"light",slots:1,workload:[1024,1024],prior:Some(&prior),requested:false,
                initial_free:high.clone(),initial_host:host,rejected:&[winner],recheck:&[]},&report,&||false,
                ||async{Ok((high.clone(),host))},||async{BenchmarkEnvironment::default()},
                |_,_,_|async{panic!("saved alternative must precede discovery")},
                |_,_,_,_|async{panic!("saved alternative must not be remeasured")},|_|Ok(())).await.unwrap();
            assert!(result.reused);
            assert_eq!(result.row.context,32768);
            assert_eq!(result.rows.len(),3);
            assert!(std::fs::read_to_string(report.archive_dir().join("trials.jsonl")).unwrap().contains("final_recovery_saved_alternative"));
        }

        #[tokio::test]
        async fn final_recovery_retains_minimum_discovery_when_alternatives_exhausted() {
            let dir=tempfile::tempdir().unwrap();
            let report=AttemptHandle::start(dir.path(),"final-resume");
            let base=[2,1];let free=vec![8*GIB,8*GIB];let host=Some(16*GIB);
            let run_input=|rejected|SearchInput{requested_minimum:32768,baseline:&base,native_proportional:None,devices:&DEVICES,
                contexts:vec![65536,32768],seeds:&[],mode:"none".into(),explicit_pipeline:Some(false),recommended:true,
                policy:"light",slots:1,workload:[1024,1024],prior:None,requested:false,initial_free:free.clone(),initial_host:host,
                rejected,recheck:&[]};
            let result=run_candidate_flow(run_input(&[]),&report,&||false,||async{Ok((free.clone(),host))},
                ||async{BenchmarkEnvironment::default()},|family,_,_|{let free=&free;async move{
                    let c=AdaptiveCandidate{context:32768,..family[0].clone()};
                    let depth=c.split.iter().sum::<u32>();
                    if depth==3 {
                        let minimum_plan=(0..=depth).map(|i|(vec![i,depth-i],MinimumCutMemory{
                            weights:vec![7*GIB,7*GIB],fixed:Some(vec![9*GIB,9*GIB]),
                            estimated_gpu:vec![10*GIB,10*GIB],estimated_host:GIB})).collect();
                        return Ok(DiscoveryOutcome{minimum_plan,rejected:true,minimum_payload_rejected:true,..Default::default()});
                    }
                    assert_eq!(depth,2);
                    // All sampled splits except the winning split fail.
                    if c.split!=[1,1] {
                        return Ok(DiscoveryOutcome{minimum_attempts:HashMap::from([(c,MinimumProbeEvidence{
                            rejected:true,unresolved:false,retry:None})]),rejected:true,..Default::default()});
                    }
                    Ok(DiscoveryOutcome{measurements:vec![(c.clone(),single_rate(&c,free,60.,"first".into(),BenchmarkEnvironment::default()))],..Default::default()})
                }},|_,_,_,_|async{panic!("measurement already available")},|_|Ok(())).await.unwrap();
            assert_eq!(result.row.split,vec![1,1]);
            let rejected=[AdaptiveCandidate{context:32768,split:result.row.split.clone(),mmap:"none".into(),pipeline:Some(false)}];
            let second=run_candidate_flow(run_input(&rejected),&report,&||false,||async{Ok((free.clone(),host))},
                ||async{BenchmarkEnvironment::default()},|family,_,_|{let free=&free;async move{
                    let c=AdaptiveCandidate{context:32768,..family[0].clone()};
                    assert!(c.split.iter().sum::<u32>()<3,"known impossible depth must not be allocated again");
                    assert_ne!(c.split,vec![1,1],"rejected winner must not be allocated again");
                    Ok(DiscoveryOutcome{measurements:vec![(c.clone(),single_rate(&c,free,50.,format!("fresh-{:?}",c.split),BenchmarkEnvironment::default()))],..Default::default()})
                }},|_,_,_,_|async{panic!("measurement already available")},|_|Ok(())).await.unwrap();
            assert_ne!(second.row.split,vec![1,1]);
            assert!(second.rows.iter().any(|r|r.split==vec![1,1] && r.sample_pairs[0].id=="first"));
            assert!(std::fs::read_to_string(report.archive_dir().join("trials.jsonl")).unwrap().contains("final_recovery_resume_evidence"));
        }

        #[tokio::test]
        async fn requested_execution_modes_are_not_expanded_or_overridden_by_cache() {
            for (mode,pipeline) in [("none",Some(false)),("mmap",Some(true)),("mmap",None)] {
                let dir=tempfile::tempdir().unwrap();
                let report=AttemptHandle::start(dir.path(),"single-requested-geometry");
                let base=[2,1];let free=vec![4*GIB,4*GIB];let host=Some(16*GIB);
                let incompatible=AdaptiveCandidate{context:8192,split:base.to_vec(),
                    mmap:if mode=="none"{"mmap".into()}else{"none".into()},pipeline:Some(true)};
                let mut stale=single_rate(&incompatible,&free,10000.,"old-other-mmap".into(),BenchmarkEnvironment::default());
                stale.qualified=true;
                let mut stale_rows=vec![stale];
                if let Some(v)=pipeline {
                    let opposite=AdaptiveCandidate{context:8192,split:base.to_vec(),mmap:mode.into(),pipeline:Some(!v)};
                    let mut row=single_rate(&opposite,&free,20000.,"old-other-pipeline".into(),BenchmarkEnvironment::default());
                    row.qualified=true;stale_rows.push(row);
                }
                let prior=Profile{searched_min_context:0,schema:3,key:"a".repeat(64),full_layers:3,searched_free:free.clone(),searched_policy:Some("off".into()),
                    prompt_tokens:256,generated_tokens:64,rows:stale_rows,expanded:true,observed_at:0,calibration_seconds:None};
                let result=run_candidate_flow(SearchInput{requested_minimum:0,baseline:&base,native_proportional:None,devices:&DEVICES,contexts:vec![8192],seeds:&[],
                    mode:mode.into(),explicit_pipeline:pipeline,recommended:false,policy:"off",slots:1,workload:[1024,1024],
                    prior:Some(&prior),requested:false,initial_free:free.clone(),initial_host:host,rejected:&[],recheck:&[]},
                    &report,&||false,||async{Ok((free.clone(),host))},||async{BenchmarkEnvironment::default()},
                    |family,_,_minimum_history|async move{
                        assert!(family.iter().all(|c|c.mmap==mode && c.pipeline==pipeline));
                        assert_eq!(family.len(),1);
                        Ok(DiscoveryOutcome{finalists:if family[0].split==base{family.into_iter().map(screened_fixture).collect()}else{vec![]},..Default::default()})
                    },|c,f,_,_|async move{
                        assert_eq!(c.mmap,mode);assert_eq!(c.pipeline,pipeline);
                        Ok(TrialOutcome::Verified(single_rate(&c,&f,60.,"new-requested".into(),BenchmarkEnvironment::default())))
                    }, |_|Ok(())).await.unwrap();
                assert!(!result.reused);
                assert_eq!(result.row.load_mode.as_deref(),Some(mode));
                assert_eq!(result.row.pipeline_parallelism,pipeline.or(Some(false)));
                assert_eq!(result.row.decode_tps,60.);
            }
        }

        #[tokio::test]
        async fn unresolved_full_gpu_discovery_is_not_capacity_exhaustion_or_ram_consent() {
            let dir=tempfile::tempdir().unwrap();
            let report=AttemptHandle::start(dir.path(),"unresolved-flow");
            let base=[2,1];let free=vec![4*GIB,4*GIB];let host=Some(16*GIB);
            let schedules=Mutex::new(0usize);
            let result=run_candidate_flow(SearchInput{requested_minimum:0,baseline:&base,native_proportional:None,devices:&DEVICES,contexts:vec![8192],seeds:&[],mode:"none".into(),
                explicit_pipeline:Some(false),recommended:true,policy:"light",slots:1,workload:[1024,1024],prior:None,requested:false,initial_free:free.clone(),initial_host:host,rejected:&[],recheck:&[]},
                &report,&||false,||async{Ok((free.clone(),host))},||async{BenchmarkEnvironment::default()},
                |_,_,_minimum_history|{let schedules=&schedules;async move{*schedules.lock().unwrap()+=1;Ok(DiscoveryOutcome{unresolved:true,..Default::default()})}},
                |_,_,_,_|async{panic!("unresolved discovery must not launch sustained inference")}, |_|Ok(())).await;
            assert!(matches!(result,Err(err) if err.contains("unresolved")));
            assert!(!attempt(dir.path(),"unresolved-flow").unwrap().full_scan_failed);
            assert_eq!(*schedules.lock().unwrap(),1);
        }

        #[tokio::test]
        async fn native_feasibility_boundary_and_historical_context_are_only_sustained_finalists() {
            let dir=tempfile::tempdir().unwrap();
            let report=AttemptHandle::start(dir.path(),"feasibility-first");
            let base=[15,10];let free=vec![12*GIB,8*GIB];let host=Some(32*GIB);
            let seeds=[crate::model_profiles::PlacementSeed{context:143360,tensor_split:vec![0.6,0.4],mmap:false}];
            let contexts=adaptive_contexts(8192,true,262144,1,&seeds,0);
            let screened=Mutex::new(Vec::<Vec<u32>>::new());
            let measured=Mutex::new(Vec::<(u32,bool)>::new());
            let result=run_candidate_flow(SearchInput{requested_minimum:0,baseline:&base,native_proportional:None,devices:&DEVICES,contexts,seeds:&seeds,mode:"none".into(),
                explicit_pipeline:Some(false),recommended:true,policy:"off",slots:1,workload:[1024,1024],prior:None,requested:false,initial_free:free.clone(),initial_host:host,rejected:&[],recheck:&[]},
                &report,&||false,||async{Ok((free.clone(),host))},||async{BenchmarkEnvironment::default()},
                |c,history,_minimum_history|{let screened=&screened;async move{
                    screened.lock().unwrap().push(c[0].split.clone());
                    if c[0].split!=base{return Ok(DiscoveryOutcome::default());}
                    assert_eq!(c[0].context,262144);
                    assert!(c.iter().any(|x|x.context==512));
                    let old=c.iter().find(|x|x.context==143360).unwrap().clone();
                    assert!(history.contains(&old));
                    let mut boundary=old.clone();boundary.context=147456;
                    Ok(DiscoveryOutcome{finalists:vec![screened_fixture(boundary),screened_fixture(old)],..Default::default()})
                }},|c,f,_,historical|{let measured=&measured;async move{
                    measured.lock().unwrap().push((c.context,historical));
                    Ok(TrialOutcome::Verified(single_rate(&c,&f,if historical{60.}else{55.},format!("context-{}",c.context),BenchmarkEnvironment::default())))
                }}, |_|Ok(())).await.unwrap();
            assert_eq!(*measured.lock().unwrap(),vec![(147456,false),(143360,true)]);
            assert_eq!(result.row.context,143360);
            assert_eq!(result.rows.iter().filter(|r|r.is_qualified()).count(),1);
            assert!(screened.lock().unwrap().len()<26);
        }

        #[tokio::test]
        async fn candidate_flow_repeats_competitive_leaders_but_not_incomparable_observations_indefinitely() {
            let dir=tempfile::tempdir().unwrap();
            let report=AttemptHandle::start(dir.path(),"repeat-finalists");
            let base=[2,1];let free=vec![4*GIB,4*GIB];let host=Some(16*GIB);
            let idle=BenchmarkEnvironment{pool:ContentionSnapshot::default(),gpu_utilization:Some(vec![0,0])};
            let busy=BenchmarkEnvironment{pool:ContentionSnapshot::default(),gpu_utilization:Some(vec![42,0])};
            let calls=Mutex::new(Vec::<String>::new());
            // Both contexts must be genuine challengers. The smaller is a
            // historical healthy placement, not a dominated anonymous ring.
            let seeds=[crate::model_profiles::PlacementSeed{context:8192,tensor_split:vec![2./3.,1./3.],mmap:false}];
            let result=run_candidate_flow(SearchInput{requested_minimum:0,baseline:&base,native_proportional:None,devices:&DEVICES,contexts:vec![8192,16384],seeds:&seeds,mode:"none".into(),
                explicit_pipeline:Some(false),recommended:true,policy:"off",slots:1,workload:[1024,1024],prior:None,requested:false,initial_free:free.clone(),initial_host:host,rejected:&[],recheck:&[]},
                &report,&||false,||async{Ok((free.clone(),host))},||async{idle.clone()},
                |c,_,_minimum_history|async move{Ok(DiscoveryOutcome{finalists:if c[0].split==base{c.into_iter().map(screened_fixture).collect()}else{vec![]},..Default::default()})},
                |c,f,_,_|{let calls=&calls;let idle=&idle;let busy=&busy;async move{
                    let mut calls=calls.lock().unwrap();
                    let key=c.context.to_string();
                    let repeated=calls.contains(&key);
                    calls.push(key);
                    let env=if repeated && c.context==16384{busy.clone()}else{idle.clone()};
                    Ok(TrialOutcome::Verified(single_rate(&c,&f,if c.context==16384{60.}else{59.},format!("sample-{}",calls.len()),env)))
                }}, |_|Ok(())).await.unwrap();
            assert_eq!(*calls.lock().unwrap(),vec!["16384","8192","16384","8192"]);
            assert_eq!(result.row.load_mode.as_deref(),Some("none"));
            assert_eq!(result.rows.iter().filter(|r|r.is_qualified()).count(),1);
            assert_eq!(result.rows.iter().map(|r|r.samples).sum::<u32>(),4);
        }
        #[tokio::test]
        async fn historical_auto_fallback_full_workload_and_cached_alternative() {
            let dir=tempfile::tempdir().unwrap();
            let report=AttemptHandle::start(dir.path(),"historical");
            let seeds=[crate::model_profiles::PlacementSeed{context:143360,tensor_split:vec![0.6,0.4],mmap:false}];
            let base=[15,10];let free=vec![16*GIB,9097*1048576];let host=Some(32*GIB);
            let workload=benchmark_workload(143360,&History::default());
            assert_eq!(workload,[256,64]);
            let contexts=adaptive_contexts(143360,false,262144,1,&seeds,0);
            assert_eq!(contexts,vec![143360]);
            assert!(adaptive_contexts(8192,true,262144,1,&seeds,0).contains(&143360));
            let calls=Mutex::new(Vec::new());
            let allocation=Mutex::new(Vec::new());
            let selected=run_candidate_flow(SearchInput{requested_minimum:0,baseline:&base,native_proportional:None,devices:&DEVICES,contexts:contexts.clone(),seeds:&seeds,mode:"none".into(),
                explicit_pipeline:None,recommended:false,policy:"off",slots:1,workload,prior:None,requested:false,initial_free:free.clone(),initial_host:host,rejected:&[],recheck:&[]},
                &report,&||false,||async{Ok((free.clone(),host))},||async{BenchmarkEnvironment::default()},|c,_,_minimum_history|async{Ok(DiscoveryOutcome{finalists:c.into_iter().map(screened_fixture).collect(),..Default::default()})},
                |c,f,h,historical| {
                    let calls=&calls;let allocation=&allocation;let report=&report;
                    async move {
                        calls.lock().unwrap().push(c.clone());
                        let is_seed=c.split==[15,10] && c.mmap=="none";
                        let alternate=c.split==[16,9] && c.mmap=="none";
                        if !(is_seed||alternate) || c.pipeline==Some(true) {return Ok(TrialOutcome::Failed{oom:false});}
                        if is_seed {assert!(historical);}
                        let names=vec!["CUDA0".into(),"CUDA1".into()];
                        evaluate_candidate(&c,&names,f.clone(),h,historical,workload,workload,report,&||false,
                            |_| async {Ok(vec![ContextMemoryRow{name:"CUDA0".into(),model:10*GIB,context:2*GIB,compute:8*GIB,file_backed_lookup_bytes:None,file_backed_model_bytes:None},
                                ContextMemoryRow{name:"CUDA1".into(),model:6757*1048576,context:1199*1048576,compute:1662*1048576,file_backed_lookup_bytes:None,file_backed_model_bytes:None},
                                ContextMemoryRow{name:"Host".into(),model:GIB,context:0,compute:0,file_backed_lookup_bytes:None,file_backed_model_bytes:None}])},
                            ||async {
                                allocation.lock().unwrap().push(c.clone());
                                let result=(||{
                                    let (prefill,decode)=validated_completion_rates(&completion(workload,500.,if is_seed{60.}else{45.}),workload)?;
                                    let used=if is_seed{[12*GIB,8*GIB]}else{[11*GIB,7*GIB]};
                                    let conditions=BenchmarkConditions{shape:workload,before:BenchmarkEnvironment::default(),observed_pool:vec![],after:Some(BenchmarkEnvironment::default())};
                                    Ok(Measurement{rate:Rate{context:c.context,split:c.split.clone(),prefill_tps:prefill,decode_tps:decode,samples:1,
                                        sample_pairs:vec![BenchmarkSample{id:format!("fixture-{:?}",c.split),prefill_tps:prefill,decode_tps:decode,conditions:conditions.clone()}],qualified:false,conditions:Some(conditions),
                                        memory:f.iter().zip(used).map(|(&start,n)|ObservedVram{start_free_bytes:start,min_free_bytes:start-n,reserve_bytes:0}).collect(),
                                        pipeline_parallelism:Some(false),host_model_mib:Some(1024.),file_backed_model_bytes:None,gpu_model_mib:vec![10240.,6757.],allocation_pci:DEVICES.to_vec(),allocated_gpu_mib_lower_bound:used.iter().map(|&n| n as f64/1048576.).collect(),load_mode:None,host_required_bytes:None},
                                        prompt_hash:"a".repeat(64),host_mib:1024.,allocation_notes:"auto fallback disabled".into(),host_buffer_bytes:Some(GIB),geometry_verified:true})
                                })();
                                (result,TrialClock::new().finish(true))
                            }).await
                    }
                }, |_|Ok(())).await.unwrap();
            assert_eq!(selected.row.split,base);
            assert_eq!(selected.row.pipeline_parallelism,Some(false));
            assert_eq!(selected.row.decode_tps,60.);
            assert_eq!(allocation.lock().unwrap().len(),2);
            assert_eq!(allocation.lock().unwrap()[0].pipeline,None);
            assert_eq!(calls.lock().unwrap()[0].split,base);
            let mut incomplete=completion(workload,500.,10000.);
            incomplete["timings"]["predicted_n"]=json!(16);
            assert!(validated_completion_rates(&incomplete,workload).is_err());
            let mut cached=completion(workload,500.,10000.);
            cached["timings"]["cache_n"]=json!(512);
            assert!(validated_completion_rates(&cached,workload).is_err());
            let key="a".repeat(64);
            report.update(|a|{a.key=Some(key.clone());a.workload=Some(workload);a.physical_free=free.clone();});
            report.reason("cancelled","fixture interrupted after verified candidates");
            let resumed=AttemptHandle::start(dir.path(),"historical");
            let recovered=recover_interrupted_profile(&resumed,&key,25,workload).unwrap();
            assert!(!recovered.expanded);
            assert_eq!(recovered.rows.len(),2);
            assert!(recover_interrupted_profile(&resumed,&"b".repeat(64),25,workload).is_none());
            let continuation=run_candidate_flow(SearchInput{requested_minimum:0,baseline:&base,native_proportional:None,devices:&DEVICES,contexts:contexts.clone(),seeds:&seeds,mode:"none".into(),
                explicit_pipeline:None,recommended:false,policy:"off",slots:1,workload,prior:Some(&recovered),requested:false,initial_free:free.clone(),initial_host:host,rejected:&[],recheck:&[]},
                &resumed,&||false,||async{Ok((free.clone(),host))},||async{BenchmarkEnvironment::default()},|c,_,_minimum_history|async{Ok(DiscoveryOutcome{finalists:c.into_iter().map(screened_fixture).collect(),..Default::default()})},
                |c,_,_,_| {
                    assert!(!recovered.rows.iter().any(|r|matches_candidate(r,&c)),"repeated a compatible verified geometry");
                    async{Ok(TrialOutcome::Failed{oom:false})}
                }, |_|Ok(())).await.unwrap();
            assert_eq!(continuation.row.split,base);
            let p=Profile{searched_min_context:0,schema:3,key:key.clone(),full_layers:25,searched_free:free.clone(),searched_policy:Some("off".into()),prompt_tokens:workload[0],generated_tokens:workload[1],rows:selected.rows,
                expanded:true,observed_at:0,calibration_seconds:None};
            write_json(&dir.path().join("profiles").join(format!("{key}.json")),&p).unwrap();
            let p=profile(dir.path(),&key).unwrap();
            let failed_final=AdaptiveCandidate{context:143360,split:vec![15,10],mmap:"none".into(),pipeline:Some(false)};
            for (available,expected,rejected) in [(free.clone(),vec![15,10],vec![]),(vec![13*GIB,7*GIB],vec![16,9],vec![]),
                (free.clone(),vec![16,9],vec![failed_final])] {
                let warm=AttemptHandle::start(dir.path(),"historical");
                let result=run_candidate_flow(SearchInput{requested_minimum:0,baseline:&base,native_proportional:None,devices:&DEVICES,contexts:contexts.clone(),seeds:&seeds,mode:"none".into(),
                    explicit_pipeline:None,recommended:false,policy:"off",slots:1,workload,prior:Some(&p),requested:false,initial_free:available.clone(),initial_host:host,rejected:&rejected,recheck:&[]},
                    &warm,&||false,||async{Ok((available.clone(),host))},||async{BenchmarkEnvironment::default()},|_,_,_minimum_history|async{panic!("cache reuse must not schedule native screening")},
                    |_,_,_,_|async{panic!("compatible measurements must be reused before fresh calibration")}, |_|Ok(())).await.unwrap();
                assert!(result.reused);assert_eq!(result.row.split,expected);
                let journal=warm.archive_dir().join("trials.jsonl");
                if rejected.is_empty(){assert!(!journal.exists());}
                else {
                    let entries=std::fs::read_to_string(journal).unwrap().lines()
                        .map(|l|serde_json::from_str::<Value>(l).unwrap()).collect::<Vec<_>>();
                    assert_eq!(entries.len(),1);
                    assert_eq!(entries[0]["trial"]["status"],"final_recovery_saved_alternative");
                    assert_eq!(entries[0]["trial"]["rate"]["split"],json!(expected));
                }
                assert!(attempt(dir.path(),"historical").unwrap().trials.is_empty());
            }
        }

        #[tokio::test]
        async fn heretic_pipeline_estimate_does_not_veto_native_fallback() {
            let dir=tempfile::tempdir().unwrap();
            let report=AttemptHandle::start(dir.path(),"heretic-fallback");
            let names=vec!["CUDA0".into(),"CUDA1".into()];
            let free=vec![16*GIB,9097*1048576];
            for context in [131072,143360] {
                let c=AdaptiveCandidate{context,split:vec![15,10],mmap:"none".into(),pipeline:None};
                let used=[12*GIB, (6757+1199+845)*1048576];
                let outcome=evaluate_candidate(&c,&names,free.clone(),Some(32*GIB),true,INTERACTIVE_SHAPE,[1024,1024],&report,&||false,
                    |_|async{Ok(vec![ContextMemoryRow{name:"CUDA0".into(),model:10*GIB,context:2*GIB,compute:GIB,file_backed_lookup_bytes:None,file_backed_model_bytes:None},
                        ContextMemoryRow{name:"CUDA1".into(),model:6757*1048576,context:1199*1048576,compute:1662*1048576,file_backed_lookup_bytes:None,file_backed_model_bytes:None},
                        ContextMemoryRow{name:"Host".into(),model:GIB,context:0,compute:0,file_backed_lookup_bytes:None,file_backed_model_bytes:None}])},
                    ||async{let conditions=BenchmarkConditions{shape:INTERACTIVE_SHAPE,before:BenchmarkEnvironment::default(),observed_pool:vec![],after:Some(BenchmarkEnvironment::default())};
                        (Ok(Measurement{rate:Rate{context,split:vec![15,10],prefill_tps:500.,decode_tps:50.,samples:1,
                        sample_pairs:vec![BenchmarkSample{id:format!("fixture-{context}"),prefill_tps:500.,decode_tps:50.,conditions:conditions.clone()}],qualified:false,conditions:Some(conditions),
                        memory:free.iter().zip(used).map(|(&start,n)|ObservedVram{start_free_bytes:start,min_free_bytes:start-n,reserve_bytes:0}).collect(),
                        pipeline_parallelism:Some(false),host_model_mib:Some(1024.),file_backed_model_bytes:None,gpu_model_mib:vec![10240.,6757.],
                        allocation_pci:DEVICES.to_vec(),allocated_gpu_mib_lower_bound:used.iter().map(|&n|n as f64/1048576.).collect(),
                        load_mode:None,host_required_bytes:None},prompt_hash:"a".repeat(64),host_mib:1024.,
                        allocation_notes:"native fallback disabled pipeline".into(),host_buffer_bytes:Some(GIB),geometry_verified:true}),
                        TrialClock::new().finish(true))}).await.unwrap();
                assert!(matches!(outcome,TrialOutcome::Verified(r) if r.context==context && r.pipeline_parallelism==Some(false)));
            }
        }

        #[tokio::test]
        async fn historical_assigned_weights_cannot_exceed_dedicated_vram() {
            let dir=tempfile::tempdir().unwrap();
            let report=AttemptHandle::start(dir.path(),"historical-pressure");
            let names=vec!["CUDA0".into(),"CUDA1".into()];
            let candidate=AdaptiveCandidate{context:8192,split:vec![41,25],mmap:"mmap".into(),pipeline:Some(false)};
            let free=vec![14*GIB,GIB];
            let outcome=evaluate_candidate(&candidate,&names,free.clone(),Some(10*GIB),true,INTERACTIVE_SHAPE,[1024,1024],&report,&||false,
                |_|async{Ok(vec![ContextMemoryRow{name:"CUDA0".into(),model:5*GIB,context:0,compute:0,file_backed_lookup_bytes:None,file_backed_model_bytes:None},
                    ContextMemoryRow{name:"CUDA1".into(),model:4*GIB,context:0,compute:0,file_backed_lookup_bytes:None,file_backed_model_bytes:None},
                    ContextMemoryRow{name:"Host".into(),model:1,context:0,compute:0,file_backed_lookup_bytes:None,file_backed_model_bytes:None}])},
                ||async{panic!("historical weight bound must not launch a shared-memory oversubscription")}).await.unwrap();
            assert!(matches!(outcome,TrialOutcome::WeightBound(w) if w==vec![5*GIB,4*GIB]));
            let conditions=BenchmarkConditions{shape:INTERACTIVE_SHAPE,before:BenchmarkEnvironment::default(),observed_pool:vec![],after:Some(BenchmarkEnvironment::default())};
            let rows=[Rate{context:8192,split:vec![41,25],prefill_tps:500.,decode_tps:60.,samples:1,
                sample_pairs:vec![BenchmarkSample{id:"historical-pressure".into(),prefill_tps:500.,decode_tps:60.,conditions:conditions.clone()}],qualified:true,conditions:Some(conditions),
                memory:vec![ObservedVram{start_free_bytes:14*GIB,min_free_bytes:9*GIB,reserve_bytes:0},ObservedVram{start_free_bytes:6*GIB,min_free_bytes:5*GIB,reserve_bytes:0}],
                pipeline_parallelism:Some(false),host_model_mib:Some(1.),file_backed_model_bytes:None,gpu_model_mib:vec![5120.,4096.],allocation_pci:DEVICES.to_vec(),allocated_gpu_mib_lower_bound:vec![5120.,4096.],load_mode:Some("mmap".into()),host_required_bytes:Some(1)}];
            assert!(rows[0].has_allocation_proof(&DEVICES));
            assert!(adaptive_winner(&rows,&DEVICES,66,&[8192],&[14*GIB,6*GIB],Some(10*GIB),[1024,1024],"off",Some(false),&[]).is_some());
            assert!(adaptive_winner(&rows,&DEVICES,66,&[8192],&free,Some(10*GIB),[1024,1024],"off",Some(false),&[]).is_none());
        }

        #[test]
        fn cache_requires_actual_allocation_proof_in_native_pci_order() {
            let free = vec![15037 * 1048576, 1062 * 1048576];
            let conditions=BenchmarkConditions{shape:INTERACTIVE_SHAPE,before:BenchmarkEnvironment::default(),observed_pool:vec![],after:Some(BenchmarkEnvironment::default())};
            let mut row = Rate{context:8192,split:vec![64,2],prefill_tps:500.,decode_tps:60.,samples:1,
                sample_pairs:vec![BenchmarkSample{id:"pci-proof".into(),prefill_tps:500.,decode_tps:60.,conditions:conditions.clone()}],qualified:true,conditions:Some(conditions),
                memory:vec![ObservedVram{start_free_bytes:15037*1048576,min_free_bytes:5000*1048576,reserve_bytes:0},
                            ObservedVram{start_free_bytes:9061*1048576,min_free_bytes:8000*1048576,reserve_bytes:0}],
                pipeline_parallelism:Some(false),host_model_mib:Some(1.),file_backed_model_bytes:None,gpu_model_mib:vec![8583.71,976.49],
                allocation_pci:DEVICES.to_vec(),allocated_gpu_mib_lower_bound:vec![9169.785,1181.435],
                load_mode:Some("mmap".into()),host_required_bytes:Some(1)};
            let eligible=|r:&Rate,available:&[u64],devices:&[PciId]| adaptive_winner(std::slice::from_ref(r),devices,66,&[8192],available,Some(GIB),[1024,1024],"off",Some(false),&[]).is_some();
            assert!(!eligible(&row,&free,&DEVICES));
            let enough=vec![15037*1048576,1181*1048576];
            assert!(eligible(&row,&enough,&DEVICES));
            assert!(!eligible(&row,&enough,&[DEVICES[1],DEVICES[0]]));
            row.allocation_pci.clear();
            row.allocated_gpu_mib_lower_bound.clear();
            assert!(!eligible(&row,&enough,&DEVICES));
            row.allocation_pci=DEVICES.to_vec();
            row.allocated_gpu_mib_lower_bound=vec![9169.785,0.];
            assert!(!eligible(&row,&enough,&DEVICES));
            row.split=vec![66,0];row.gpu_model_mib[1]=0.;
            assert!(eligible(&row,&enough,&DEVICES));
        }

        #[test]
        fn sustained_ranking_rejects_a_transient_peak() {
            let workload=[1024,1024];
            let a=median_rates(&[(1523.,57.18),(1274.,47.20),(1247.,45.91)],workload).unwrap();
            let b=median_rates(&[(1515.,60.98),(1407.,60.76),(1478.,57.90)],workload).unwrap();
            let score=|(p,d):(f64,f64)|1024./p+1024./d;
            assert!(score(b)<score(a));
            assert_eq!(a,(1274.,47.20));
            assert_eq!(median_rates(&[(1500.,100.)],workload).unwrap(),(1500.,100.));
            assert!(median_rates(&[],workload).is_err());
            assert!(median_rates(&[(1500.,0.)],workload).is_err());
        }

        #[test]
        fn finalist_repeat_requires_comparable_variation_and_retains_actual_pairs() {
            let w=[1024,1024];
            let idle=BenchmarkEnvironment{pool:ContentionSnapshot::default(),gpu_utilization:Some(vec![0,0])};
            let conditions=BenchmarkConditions{shape:INTERACTIVE_SHAPE,before:idle.clone(),observed_pool:vec![idle.pool.clone()],after:Some(idle.clone())};
            let row=|context,id:&str,decode|Rate{context,split:vec![2,1],prefill_tps:500.,decode_tps:decode,samples:1,
                sample_pairs:vec![BenchmarkSample{id:id.into(),prefill_tps:500.,decode_tps:decode,conditions:conditions.clone()}],qualified:false,conditions:Some(conditions.clone()),
                memory:vec![ObservedVram{start_free_bytes:4*GIB,min_free_bytes:3*GIB,reserve_bytes:0};2],
                pipeline_parallelism:Some(false),host_model_mib:Some(1.),file_backed_model_bytes:None,gpu_model_mib:vec![1024.,1024.],allocation_pci:DEVICES.to_vec(),
                allocated_gpu_mib_lower_bound:vec![1024.,1024.],load_mode:Some("none".into()),host_required_bytes:Some(1)};
            let first=row(8192,"a",60.);let close=row(4096,"b",59.);
            assert!(!first.is_qualified());
            assert!(finalist_needs_repeat(&first,&close,&[],w,&idle));
            let mut rows=vec![first.clone()];
            merge_measurement_for_workload(&mut rows,row(8192,"c",57.),w);
            assert_eq!(rows[0].samples,2);
            assert_eq!(rows[0].decode_tps,57.);
            let repeated=rows[0].clone();merge_measurement_for_workload(&mut rows,repeated,w);
            assert_eq!(rows[0].samples,2);
            assert!(rows[0].valid_samples());
            assert!(finalist_needs_repeat(&close,&rows[0],&rows,w,&idle));
            assert!(!finalist_needs_repeat(&rows[0],&row(2048,"d",20.),&rows,w,&idle));
            assert!(!finalist_needs_repeat(&close,&rows[0],&rows,w,&BenchmarkEnvironment::default()));
            rows[0].qualified=true;
            assert!(rows[0].is_qualified());
            merge_measurement_for_workload(&mut rows,row(8192,"e",58.),w);
            assert!(!rows[0].is_qualified());
            assert_eq!(rows[0].samples,3);
            assert_eq!(rows[0].decode_tps,58.);
        }

        #[test]
        fn contention_conditions_preserve_distinct_measurements_without_ranking_priority() {
            let idle=BenchmarkEnvironment{pool:ContentionSnapshot::default(),gpu_utilization:Some(vec![0,0])};
            let busy=BenchmarkEnvironment{pool:ContentionSnapshot::default(),gpu_utilization:Some(vec![42,0])};
            let shape=INTERACTIVE_SHAPE;
            let conditions=|env:BenchmarkEnvironment| BenchmarkConditions{shape,before:env.clone(),observed_pool:vec![env.pool.clone()],after:Some(env)};
            let clean=conditions(idle.clone());
            assert!(clean.comparable_variance(&conditions(idle.clone())));
            assert!(!clean.comparable_variance(&conditions(busy.clone())));
            let mut different_shape=conditions(idle.clone());
            different_shape.shape=[1024,512];
            assert!(!clean.comparable_variance(&different_shape));
            assert!(!clean.comparable_variance(&conditions(BenchmarkEnvironment::default())));
            let row=Rate{context:8192,split:vec![2,1],prefill_tps:500.,decode_tps:50.,samples:1,
                sample_pairs:vec![BenchmarkSample{id:"clean".into(),prefill_tps:500.,decode_tps:50.,conditions:clean.clone()}],qualified:true,conditions:Some(clean),
                memory:vec![ObservedVram{start_free_bytes:4*GIB,min_free_bytes:3*GIB,reserve_bytes:0};2],
                pipeline_parallelism:Some(false),host_model_mib:Some(1.),file_backed_model_bytes:None,gpu_model_mib:vec![1024.,1024.],allocation_pci:DEVICES.to_vec(),
                allocated_gpu_mib_lower_bound:vec![1024.,1024.],load_mode:Some("none".into()),host_required_bytes:Some(1)};
            let mut alternative=row.clone();alternative.conditions=Some(conditions(busy.clone()));alternative.decode_tps=80.;
            alternative.sample_pairs[0]=BenchmarkSample{id:"busy".into(),prefill_tps:500.,decode_tps:80.,conditions:conditions(busy.clone())};
            let mut rows=vec![row];merge_measurement_for_workload(&mut rows,alternative,shape);
            assert_eq!(rows.len(),2);
            assert!(!rows[0].conditions.as_ref().unwrap().comparable_variance(rows[1].conditions.as_ref().unwrap()));
            assert_eq!(rows[0].conditions.as_ref().unwrap().quality(&idle),0);
            assert_eq!(rows[1].conditions.as_ref().unwrap().quality(&idle),3);
            assert_eq!(rows[1].conditions.as_ref().unwrap().quality(&busy),0);
            let winner=adaptive_winner(&rows,&DEVICES,3,&[8192],&[4*GIB,4*GIB],Some(GIB),shape,"off",Some(false),&[]).unwrap();
            assert_eq!(winner.decode_tps,80.);
        }

        #[tokio::test]
        async fn heretic_larger_faster_placement_wins_despite_incidental_gpu_activity() {
            // Reproduce the 2026-12-02 Dev receipt: 16:9 at 120832 tokens
            // versus 15:10 at 184064 tokens. Both fit the supplied live
            // capacity. Separate allocation-rejection tests cover deficits.
            let free=vec![15000*1048576,10000*1048576];
            let host=Some(16*GIB);
            let workload=[1024,1024];
            let idle=BenchmarkEnvironment{pool:ContentionSnapshot::default(),gpu_utilization:Some(vec![1,0])};
            let mut changed=idle.clone();changed.gpu_utilization=Some(vec![1,3]);
            let row=|context,split:Vec<u32>,prefill,decode,observed:[u64;2],lower:Vec<f64>,after:BenchmarkEnvironment| {
                let c=AdaptiveCandidate{context,split,mmap:"none".into(),pipeline:Some(false)};
                let mut r=single_rate(&c,&free,decode,format!("receipt-{context}"),idle.clone());
                r.prefill_tps=prefill;r.sample_pairs[0].prefill_tps=prefill;
                r.conditions.as_mut().unwrap().after=Some(after.clone());
                r.sample_pairs[0].conditions.after=Some(after);
                r.allocated_gpu_mib_lower_bound=lower;
                r.memory=free.iter().zip(observed).map(|(&f,mib)|ObservedVram{start_free_bytes:f,min_free_bytes:f-mib*1048576,reserve_bytes:0}).collect();
                r
            };
            let small=row(120832,vec![16,9],1412.2073,59.7540,[14681,8675],vec![13960.8589,7858.6776],idle.clone());
            let large=row(184064,vec![15,10],1550.7520,70.6669,[14675,9878],vec![14068.1926,9362.7504],changed);
            assert_eq!(small.conditions.as_ref().unwrap().quality(&idle),0);
            assert_eq!(large.conditions.as_ref().unwrap().quality(&idle),3);
            assert!(workload_seconds(&large,workload)<workload_seconds(&small,workload));
            let contexts=[small.context,large.context];
            let rows=vec![small.clone(),large.clone()];
            assert_eq!(adaptive_winner(&rows,&DEVICES,25,&contexts,&free,host,workload,"off",Some(false),&[]).unwrap().context,184064);
            // Genuine capacity rejection remains authoritative, independently
            // of the background-activity ranking correction.
            assert_eq!(adaptive_winner(&rows,&DEVICES,25,&contexts,&[free[0],9000*1048576],host,workload,"off",Some(false),&[]).unwrap().context,120832);
            // Exercise the actual cache reuse path: no new workers may be
            // launched just because the winning benchmark's activity differed.
            let mut saved=rows.clone();saved[0].qualified=true;
            let prior=Profile{searched_min_context:0,schema:3,key:"a".repeat(64),full_layers:25,searched_free:free.clone(),searched_policy:Some("off".into()),
                prompt_tokens:workload[0],generated_tokens:workload[1],rows:saved,expanded:true,observed_at:0,calibration_seconds:None};
            let dir=tempfile::tempdir().unwrap();let report=AttemptHandle::start(dir.path(),"heretic-activity-ranking");
            let result=run_candidate_flow(SearchInput{requested_minimum:0,baseline:&[16,9],native_proportional:None,devices:&DEVICES,contexts:contexts.to_vec(),seeds:&[],mode:"none".into(),
                explicit_pipeline:Some(false),recommended:true,policy:"off",slots:1,workload,prior:Some(&prior),requested:false,initial_free:free.clone(),initial_host:host,rejected:&[],recheck:&[]},
                &report,&||false,||async{Ok((free.clone(),host))},||async{idle.clone()},
                |_,_,_minimum_history|async{panic!("compatible cached performance must not trigger discovery")},
                |_,_,_,_|async{panic!("compatible cached performance must not trigger inference")}, |_|Ok(())).await.unwrap();
            assert!(result.reused);
            assert_eq!(result.row.context,184064);
            assert!(result.row.is_qualified());
        }

        #[tokio::test]
        async fn heretic_cached_selection_ignores_historical_system_wide_vram_pressure() {
            // Actual Dev reload on 2026-12-02: only 110592 survived the old
            // historical global-memory-delta filter, despite native bounds
            // permitting larger and faster saved configurations.
            let measured_free=vec![15000*1048576,10000*1048576];
            let live_free=vec![14465*1048576,9901*1048576];
            let host=Some(16*GIB);let workload=[1024,1024];
            let idle=BenchmarkEnvironment{pool:ContentionSnapshot::default(),gpu_utilization:Some(vec![1,0])};
            let make_row=|context,split:Vec<u32>,prefill,decode,observed:[u64;2],native:Vec<f64>| {
                let c=AdaptiveCandidate{context,split,mmap:"none".into(),pipeline:Some(false)};
                let mut r=single_rate(&c,&measured_free,decode,format!("vram-reload-{context}"),idle.clone());
                r.prefill_tps=prefill;r.sample_pairs[0].prefill_tps=prefill;
                r.memory=measured_free.iter().zip(observed).map(|(&f,mib)|ObservedVram{start_free_bytes:f,min_free_bytes:f-mib*1048576,reserve_bytes:0}).collect();
                r.allocated_gpu_mib_lower_bound=native;r
            };
            let mut small=make_row(110592,vec![16,9],1438.1328,59.3319,[13957,8618],vec![13825.8198,7773.6776]);small.qualified=true;
            let medium=make_row(120832,vec![16,9],1429.2470,60.4118,[14681,8675],vec![13960.8589,7858.6776]);
            let historical=make_row(179968,vec![15,10],1470.6964,70.8271,[14550,9889],vec![14014.1770,9308.7347]);
            let best=make_row(184064,vec![15,10],1550.7520,70.6669,[14675,9878],vec![14068.1926,9362.7504]);
            let rows=vec![small,medium,historical,best];
            let contexts=rows.iter().map(|r|r.context).collect::<Vec<_>>();
            assert_eq!(rows.iter().filter(|r|r.memory.iter().zip(&live_free).all(|(m,f)|m.start_free_bytes-m.min_free_bytes<=*f)).count(),1);
            assert!(rows.iter().all(|r|r.allocated_gpu_mib_lower_bound.iter().zip(&live_free).all(|(&mib,&f)|crate::sidecar::dedicated_allocation_fits(mib,f))));
            assert_eq!(adaptive_winner(&rows,&DEVICES,25,&contexts,&live_free,host,workload,"off",Some(false),&[]).unwrap().context,184064);
            // Actual lower-bound deficit on GPU 1 still excludes both larger
            // placements, and a rejected final launch still excludes that geometry.
            assert_eq!(adaptive_winner(&rows,&DEVICES,25,&contexts,&[live_free[0],9000*1048576],host,workload,"off",Some(false),&[]).unwrap().context,120832);
            let rejected=AdaptiveCandidate{context:184064,split:vec![15,10],mmap:"none".into(),pipeline:Some(false)};
            assert_eq!(adaptive_winner(&rows,&DEVICES,25,&contexts,&live_free,host,workload,"off",Some(false),&[rejected]).unwrap().context,179968);
            let prior=Profile{searched_min_context:0,schema:3,key:"b".repeat(64),full_layers:25,searched_free:measured_free.clone(),searched_policy:Some("off".into()),
                prompt_tokens:workload[0],generated_tokens:workload[1],rows,expanded:true,observed_at:0,calibration_seconds:None};
            let dir=tempfile::tempdir().unwrap();let report=AttemptHandle::start(dir.path(),"heretic-global-memory-drift");
            let result=run_candidate_flow(SearchInput{requested_minimum:0,baseline:&[16,9],native_proportional:None,devices:&DEVICES,contexts,seeds:&[],mode:"none".into(),
                explicit_pipeline:Some(false),recommended:true,policy:"off",slots:1,workload,prior:Some(&prior),requested:false,initial_free:live_free.clone(),initial_host:host,rejected:&[],recheck:&[]},
                &report,&||false,||async{Ok((live_free.clone(),host))},||async{idle.clone()},
                |_,_,_minimum_history|async{panic!("global memory drift must not trigger discovery")},
                |_,_,_,_|async{panic!("global memory drift must not trigger fresh calibration")}, |_|Ok(())).await.unwrap();
            assert!(result.reused);
            assert_eq!(result.row.context,184064);
            assert!(result.row.is_qualified());
        }

        #[tokio::test]
        async fn capacity_challenger_and_direct_ram_share_production_search_and_ranking() {
            let base=[3,2];let free=vec![4*GIB,4*GIB];let host=Some(16*GIB);
            let env=BenchmarkEnvironment{pool:ContentionSnapshot::default(),gpu_utilization:Some(vec![0,0])};
            let workload=[1024,1024];
            // Reproduce the observed ranking: the larger context's two
            // complete workload observations overlap the smaller one's
            // empirical uncertainty, despite a slightly worse median.
            let rows_for=|context:u32,split:Vec<u32>,pairs:&[(f64,f64)]|{
                let c=AdaptiveCandidate{context,split,mmap:"none".into(),pipeline:Some(false)};
                let mut rows=Vec::new();
                for (index,&(p,d)) in pairs.iter().enumerate(){
                    let mut r=single_rate(&c,&free,d,format!("{:?}-{context}-{index}",c.split),env.clone());
                    r.prefill_tps=p;r.sample_pairs[0].prefill_tps=p;
                    merge_measurement_for_workload(&mut rows,r,workload);
                }
                (c,rows.pop().unwrap())
            };
            let small=rows_for(2816,base.to_vec(),&[(2552.38,111.85),(2539.17,112.07)]);
            let large=rows_for(13056,vec![4,1],&[(2196.03,111.70),(2625.81,111.58)]);
            let partial=rows_for(65536,vec![3,1],&[(2500.,111.8),(2510.,112.)]);
            let slow=rows_for(131072,vec![2,2],&[(1500.,70.),(1505.,71.)]);
            assert!(workload_seconds(&small.1,workload)<workload_seconds(&large.1,workload));
            assert!(near_equivalent_workload(&small.1,&large.1,workload));
            assert!(!near_equivalent_workload(&small.1,&slow.1,workload));
            let live_rows=[
                rows_for(104192,base.to_vec(),&[(2542.29,101.88),(2604.94,103.56)]).1,
                rows_for(109312,base.to_vec(),&[(2483.68,100.09),(2295.74,98.17)]).1,
                rows_for(157440,vec![3,1],&[(2304.60,95.84),(2339.31,99.76)]).1,
                rows_for(162560,vec![3,1],&[(2370.89,97.89),(2400.,98.51)]).1,
            ];
            assert!(near_equivalent_workload(&live_rows[0],&live_rows[2],workload));
            assert!(workload_seconds(&live_rows[3],workload)<workload_seconds(&live_rows[2],workload));
            let winner=adaptive_winner(&live_rows,&DEVICES,5,&[104192,109312,157440,162560],&free,host,workload,"direct:light",Some(false),&[]).unwrap();
            assert_eq!(winner.context,162560,"direct RAM must exclude full GPU and reject a noisy dominated partial placement");
            for policy in ["off","light","direct:light","direct:balanced","direct:aggressive"] {
                let dir=tempfile::tempdir().unwrap();
                let report=AttemptHandle::start(dir.path(),"direct-capacity");
                let calls=Mutex::new(Vec::<Vec<u32>>::new());
                let result=run_candidate_flow(SearchInput{requested_minimum:0,baseline:&base,native_proportional:None,devices:&DEVICES,contexts:vec![131072],seeds:&[],
                    mode:"none".into(),explicit_pipeline:Some(false),recommended:true,policy,slots:1,workload,
                    prior:None,requested:false,initial_free:free.clone(),initial_host:host,rejected:&[],recheck:&[]},
                    &report,&||false,||async{Ok((free.clone(),host))},||async{env.clone()},
                    |family,_,_minimum_history|{let calls=&calls;let small=&small;let large=&large;let partial=&partial;let slow=&slow;async move{
                        let split=family[0].split.clone();calls.lock().unwrap().push(split.clone());
                        let depth=split.iter().sum::<u32>();
                        if depth==5 && split==[3,2] {
                            return Ok(DiscoveryOutcome{measurements:vec![small.clone()],capacity_challengers:vec![(vec![4,1],13056)],..Default::default()});
                        }
                        if depth==5 && split==[4,1] {return Ok(DiscoveryOutcome{measurements:vec![large.clone()],..Default::default()});}
                        if depth==4 && split==[3,1] {return Ok(DiscoveryOutcome{measurements:vec![partial.clone()],..Default::default()});}
                        if depth==4 && split==[2,2] {return Ok(DiscoveryOutcome{measurements:vec![slow.clone()],..Default::default()});}
                        // A lower depth with unresolved capacity has no proven
                        // winning allocation and cannot manufacture a result.
                        Ok(DiscoveryOutcome{unresolved:true,..Default::default()})
                    }},|_,_,_,_|async{panic!("retained complete samples must not reload weights")}, |_|Ok(())).await.unwrap();
                assert!(!attempt(dir.path(),"direct-capacity").unwrap().full_scan_failed);
                let calls=calls.lock().unwrap();
                let journal=std::fs::read_to_string(report.archive_dir().join("trials.jsonl")).unwrap();
                if direct_ram_policy(policy){
                    assert_eq!(calls[0].iter().sum::<u32>(),4,"first placement must already offload to RAM");
                    assert!(calls.iter().all(|s|s.iter().sum::<u32>()<5),"direct mode must never benchmark full GPU");
                    assert!(journal.contains("direct_ram_entry") && !journal.contains("authorized_ram_transition"));
                    assert_eq!(result.row.context,65536,"direct RAM should select within partial placements");
                }else{
                    assert!(calls.iter().any(|s|s==&vec![4,1]),"capacity challenger not compared");
                    assert!(calls.iter().all(|s|s.iter().sum::<u32>()==5));
                    assert_eq!(result.row.context,13056,"recovery-only mode must preserve full GPU");
                }
            }
        }

        #[tokio::test]
        async fn native_payload_excludes_only_proven_depths_and_preserves_consent() {
            let base=[3,2];let free=vec![4*GIB,4*GIB];let host=Some(16*GIB);
            let payload=DepthPayloadProof::from_layers(&[vec![3*GIB;5],vec![3*GIB;5]],5,2).unwrap();
            assert!(payload.excludes(3,&free));
            assert!(!payload.excludes(2,&free));
            assert!(!payload.excludes(3,&[5*GIB,5*GIB]));
            assert!(DepthPayloadProof::from_layers(&[vec![u64::MAX;2]],2,1).is_none());
            assert!(DepthPayloadProof::from_layers(&[vec![1;2]],3,1).is_none());
            for policy in ["off","light"] {
                let dir=tempfile::tempdir().unwrap();
                let report=AttemptHandle::start(dir.path(),"payload-capacity");
                let calls=Mutex::new(Vec::<u32>::new());
                let result=run_candidate_flow(SearchInput{requested_minimum:0,baseline:&base,native_proportional:None,devices:&DEVICES,contexts:vec![8192],seeds:&[],
                    mode:"none".into(),explicit_pipeline:Some(false),recommended:true,policy,slots:1,workload:[1024,1024],
                    prior:None,requested:false,initial_free:free.clone(),initial_host:host,rejected:&[],recheck:&[]},
                    &report,&||false,||async{Ok((free.clone(),host))},||async{BenchmarkEnvironment::default()},
                    |family,_,_minimum_history|{let calls=&calls;let payload=payload.clone();async move{
                        let depth=family[0].split.iter().sum::<u32>();calls.lock().unwrap().push(depth);
                        if depth==5{return Ok(DiscoveryOutcome{depth_payload:Some(payload),weight_rejected:true,rejected:true,..Default::default()});}
                        assert_eq!(depth,2,"impossible depths must not invoke metadata/weight scheduling");
                        Ok(DiscoveryOutcome{finalists:family.into_iter().map(screened_fixture).collect(),..Default::default()})
                    }},|c,f,_,_|async move{
                        assert_eq!(policy,"light");assert_eq!(c.split.iter().sum::<u32>(),2);
                        Ok(TrialOutcome::Verified(single_rate(&c,&f,60.,format!("payload-{:?}",c.split),BenchmarkEnvironment::default())))
                    }, |_|Ok(())).await;
                assert!(attempt(dir.path(),"payload-capacity").unwrap().full_scan_failed);
                if policy=="off"{assert!(result.is_err());assert_eq!(*calls.lock().unwrap(),vec![5]);}
                else {assert_eq!(result.unwrap().row.split.iter().sum::<u32>(),2);assert!(calls.lock().unwrap().iter().all(|&d|d==5||d==2));}
            }
        }

        #[tokio::test]
        async fn proven_weight_capacity_transitions_only_with_consent() {
            let base=[2,1];let free=vec![4*GIB,4*GIB];let host=Some(16*GIB);
            for policy in ["off","light"] {
                let dir=tempfile::tempdir().unwrap();
                let report=AttemptHandle::start(dir.path(),"weight-capacity");
                let calls=Mutex::new(Vec::<u32>::new());
                let result=run_candidate_flow(SearchInput{requested_minimum:0,baseline:&base,native_proportional:None,devices:&DEVICES,contexts:vec![8192],seeds:&[],
                    mode:"none".into(),explicit_pipeline:Some(false),recommended:true,policy,slots:1,workload:[1024,1024],
                    prior:None,requested:false,initial_free:free.clone(),initial_host:host,rejected:&[],recheck:&[]},
                    &report,&||false,||async{Ok((free.clone(),host))},||async{BenchmarkEnvironment::default()},
                    |family,_,_minimum_history|{let calls=&calls;async move{
                        let depth=family[0].split.iter().sum::<u32>();calls.lock().unwrap().push(depth);
                        if depth==3 {
                            // Each full cut has an independently measured hard
                            // weight deficit. Missing context windows do not
                            // matter when the actual weights cannot fit.
                            let assigned_weights=(0..=3).map(|i|(vec![i,3-i],vec![u64::from(i)*3*GIB,u64::from(3-i)*3*GIB])).collect();
                            return Ok(DiscoveryOutcome{assigned_weights,weight_rejected:true,rejected:true,..Default::default()});
                        }
                        // A valid partial geometry still needs real execution.
                        Ok(DiscoveryOutcome{finalists:family.into_iter().map(screened_fixture).collect(),..Default::default()})
                    }},|c,f,_,_|async move{
                        assert_eq!(policy,"light");assert_eq!(c.split.iter().sum::<u32>(),2);
                        Ok(TrialOutcome::Verified(single_rate(&c,&f,60.,format!("partial-{:?}",c.split),BenchmarkEnvironment::default())))
                    }, |_|Ok(())).await;
                assert!(attempt(dir.path(),"weight-capacity").unwrap().full_scan_failed);
                if policy=="off" {assert!(result.is_err());assert!(calls.lock().unwrap().iter().all(|d|*d==3));}
                else {assert_eq!(result.unwrap().row.split.iter().sum::<u32>(),2);}
            }
            let mut weights=HashMap::new();weights.insert(vec![2,1],vec![6*GIB,3*GIB]);
            assert!(!depth_weights_exhausted(3,&free,&weights),"one cut is not a global proof");
            weights.insert(vec![1,2],vec![4*GIB,4*GIB]);
            assert!(!weights_exceed_physical(&weights[&vec![1,2]],&free),"buffered-only shortage is not physical weight failure");
        }

        #[tokio::test]
        async fn custom_and_recommended_ram_recovery_require_authorization() {
            let dir=tempfile::tempdir().unwrap();
            let report=AttemptHandle::start(dir.path(),"ram");
            let base=[2,1];let free=vec![4*GIB,4*GIB];let host=Some(16*GIB);
            for (recommended,policy) in [(false,"off"),(false,"light"),(true,"light")] {
                let contexts=adaptive_contexts(8192,recommended,8192,1,&[],0);
                let calls=Mutex::new(Vec::new());
                let result=run_candidate_flow(SearchInput{requested_minimum:0,baseline:&base,native_proportional:None,devices:&DEVICES,contexts:contexts.clone(),seeds:&[],mode:"none".into(),
                    explicit_pipeline:Some(false),recommended,policy,slots:1,workload:[1024,1024],prior:None,requested:false,initial_free:free.clone(),initial_host:host,rejected:&[],recheck:&[]},
                    &report,&||false,||async{Ok((free.clone(),host))},||async{BenchmarkEnvironment::default()},|c,_,_minimum_history|async{Ok(DiscoveryOutcome{finalists:c.into_iter().map(screened_fixture).collect(),..Default::default()})},
                    |c,f,_,_| {let calls=&calls;async move {
                        calls.lock().unwrap().push(c.clone());
                        if c.split.iter().sum::<u32>()==3 {return Ok(TrialOutcome::Failed{oom:true});}
                        Ok(TrialOutcome::Verified(single_rate(&c,&f,50.,format!("ram-{:?}-{}",c.split,c.context),BenchmarkEnvironment::default())))
                    }}, |_|Ok(())).await;
                if policy=="off" {
                    assert!(result.is_err());assert!(calls.lock().unwrap().iter().all(|c|c.split.iter().sum::<u32>()==3));
                } else {
                    let result=result.unwrap();assert_eq!(result.row.split.iter().sum::<u32>(),2);
                    assert_eq!(result.row.context,8192);
                    assert!(calls.lock().unwrap().iter().all(|c|contexts.contains(&c.context)));
                    assert!(calls.lock().unwrap().iter().any(|c|c.split.iter().sum::<u32>()==2));
                }
            }
        }
    }

    fn adaptive_prepared(mut prep:Prepared,report:&AttemptHandle,key:&str,full:u32,row:&Rate,recommended:bool,status:&str)->Prepared {
        prep.ram=Some((key.to_owned(),row.split.clone()));
        prep.ram_mode=row.load_mode.clone().zip(row.host_required_bytes);
        prep.recommended_context=recommended.then_some(row.context);
        prep.expected_pipeline=row.pipeline_parallelism;
        prep.expected_cpu_layers=full-row.split.iter().sum::<u32>();
        prep.host_model_mib=row.host_model_mib;
        prep.file_backed_model_bytes=row.file_backed_model_bytes;
        prep.gpu_model_mib=row.gpu_model_mib.clone();
        prep.allocation_pci=row.allocation_pci.clone();
        report.update(|a|{a.status=status.into();a.context=Some(row.context);a.selected=Some(row.split.clone());
            a.selected_load_mode=row.load_mode.clone();a.selected_pipeline=row.pipeline_parallelism;a.selection_source=Some(if prep.expected_cpu_layers==0{"measured"}else{"measured_ram"}.into());
            a.detail=Some(format!("Verified {} tokens; {:?} GPU layers; {} CPU layers; pipeline {:?}; mmap {:?}; expected workload {:.3} s",row.context,row.split,prep.expected_cpu_layers,row.pipeline_parallelism,row.load_mode,workload_seconds(row,[prep.prompt,prep.generate])));});
        prep
    }
}

pub(crate) fn recommended_runtime_available(executable:&Path,cwd:&Path)->bool {
    #[cfg(windows)]
    {
        let launch=Launch{executable:executable.to_owned(),cwd:cwd.to_owned(),path_env:None,cuda_visible_devices:None,args:vec![],state:PathBuf::new()};
        !has_environment_override() && native::context_worker_supported(&launch)
    }
    #[cfg(not(windows))]
    {let _=(executable,cwd);false}
}

/// Caller holds `LAUNCH_GATE`; placement preparation and startup readiness share that reservation.
pub(crate) async fn prepare_adaptive(
    launch:&Launch,
    report:&AttemptHandle,
    recommended_context:bool,
    requested_minimum:u32,
    ram_policy:&str,
    seeds:&[crate::model_profiles::PlacementSeed],
    rejected:&[AdaptiveCandidate],
    cancelled:impl Fn()->bool,
    contention:impl Fn()->ContentionSnapshot,
)->Result<Prepared,String>{
    let started=Instant::now();
    #[cfg(windows)]
    let result=native::prepare_adaptive(launch,report,recommended_context,requested_minimum,ram_policy,seeds,rejected,cancelled,contention).await;
    #[cfg(not(windows))]
    let result={let _=(launch,recommended_context,requested_minimum,ram_policy,seeds,rejected,cancelled,contention);Err("Adaptive placement is not supported on this runtime.".into())};
    report.finish_preparation(started,result.is_ok());
    result
}

#[cfg(test)]
mod tests {
    #[test]
    fn history_migration_requires_exact_fingerprint_and_preserves_newer_requests() {
        let dir=tempfile::tempdir().unwrap();
        let state=dir.path();
        let native="a".repeat(64);
        let current="b".repeat(64);
        let wrong="c".repeat(64);
        record(state,&native,[17,900]);
        assert!(initialize_history(state,&current,Some(&wrong),None,false).requests.is_empty());
        assert!(initialize_history(state,&current,None,None,false).requests.is_empty());
        let migrated=initialize_history(state,&current,Some(&native),None,false);
        assert_eq!(migrated.key,current);
        assert_eq!(migrated.requests,VecDeque::from([[17,900]]));
        assert_eq!(history(state,&native).requests,migrated.requests);
        record(state,&current,[100,200]);
        record(state,&native,[99,99]);
        let reused=initialize_history(state,&current,Some(&native),None,false);
        assert_eq!(reused.requests,VecDeque::from([[17,900],[100,200]]));
        assert_eq!(reused.total,2);
    }

    #[test]
    fn recommended_history_migration_binds_worker_and_prefers_latest_schema() {
        let dir=tempfile::tempdir().unwrap();
        let state=dir.path();
        let native="a".repeat(64);
        let worker="b".repeat(64);
        let wrong_worker="c".repeat(64);
        let current="d".repeat(64);
        let legacy=|version|format!("{:x}",Sha256::digest(format!("recommended-v{version}:{native}:{worker}:1024").as_bytes()));
        record(state,&native,[11,12]);
        record(state,&legacy(1),[13,14]);
        record(state,&legacy(2),[15,16]);
        assert!(initialize_history(state,&current,Some(&native),Some(&wrong_worker),true).requests.is_empty());
        assert!(initialize_history(state,&current,Some(&native),None,true).requests.is_empty());
        let migrated=initialize_history(state,&current,Some(&native),Some(&worker),true);
        assert_eq!(migrated.requests,VecDeque::from([[15,16]]));
        let new_key="e".repeat(64);
        record(state,&legacy(3),[17,18]);
        assert_eq!(initialize_history(state,&new_key,Some(&native),Some(&worker),true).requests,VecDeque::from([[17,18]]));
    }

    fn fixture_gguf(path:&Path, architecture:&str) {
        fn string(bytes:&mut Vec<u8>, value:&str) {
            bytes.extend_from_slice(&(value.len() as u64).to_le_bytes());
            bytes.extend_from_slice(value.as_bytes());
        }
        let mut bytes=b"GGUF".to_vec();
        bytes.extend_from_slice(&3u32.to_le_bytes());
        bytes.extend_from_slice(&0u64.to_le_bytes());
        bytes.extend_from_slice(&1u64.to_le_bytes());
        string(&mut bytes,"general.architecture");
        bytes.extend_from_slice(&8u32.to_le_bytes());
        string(&mut bytes,architecture);
        fs::write(path,bytes).unwrap();
    }
    #[test]
    fn batched_metadata_validates_all_rows() {
        let mib=1048576u64;
        let splits=vec![vec![16,8],vec![17,7],vec![15,8],vec![14,8]];
        let tmp=tempfile::tempdir().unwrap();
        let model=tmp.path().join("model.gguf"); fixture_gguf(&model,"inkling2_loop");
        let plan=PlacementEstimatePlan {schema:3,args:vec!["--model".into(),model.to_string_lossy().into_owned(),"--parallel".into(),"4".into()],
            placements:PlacementEstimateSpec{context:262144,cache_k:"q8_0".into(),cache_v:"q8_0".into(),unified:true,splits:splits.clone()}};
        let mem=|name:&str,total:u64|ContextMemoryRow{name:name.into(),model:total*mib,context:0,compute:0,file_backed_lookup_bytes:None,file_backed_model_bytes:None};
        let result=PlacementEstimateResult{schema:3,architecture:"inkling2_loop".into(),context:262144,
            cache_k:"q8_0".into(),cache_v:"q8_0".into(),unified:true,parallel:4,
            devices:vec![PlacementEstimateDevice{name:"CUDA0".into(),pci:"0000:01:00.0".into()},PlacementEstimateDevice{name:"CUDA1".into(),pci:"0000:02:00.0".into()}],
            rows:splits.iter().zip([15366,17716,14649,13931]).map(|(split,used)|PlacementEstimateRow{
                split:split.clone(),seconds:0.2,memory:vec![mem("CUDA0",used),mem("CUDA1",8972),mem("Host",2500)]
            }).collect(),seconds:1.,weight_loads:0};
        let names=vec!["CUDA0".into(),"CUDA1".into()];
        assert_eq!(validate_placement_estimate(&result,&plan,&names),Some(()));
        let mut malformed=result;
        malformed.rows[0].memory[1].name="CUDA0".into();
        assert!(validate_placement_estimate(&malformed,&plan,&names).is_none());
    }

    #[test]
    fn ordinary_mmap_accounting_preserves_cache_and_context_residency() {
        let mapped=51_219_961_720u64;
        let mut row=ContextMemoryRow{name:"Host".into(),model:mapped+17_359_712,
            context:56_741_888,compute:40_099_136,file_backed_lookup_bytes:Some(110_595_290_400),
            file_backed_model_bytes:Some(mapped)};
        assert_eq!(row.resident_model_bytes(),Some(17_359_712));
        assert_eq!(row.resident_total_bytes(),Some(114_200_736));
        row.file_backed_model_bytes=None;
        assert_eq!(row.resident_total_bytes(),Some(mapped+114_200_736));
        row.file_backed_model_bytes=Some(row.model+1);
        assert_eq!(row.resident_total_bytes(),None);
        row.name="CUDA0".into();row.file_backed_model_bytes=Some(0);
        assert_eq!(row.resident_total_bytes(),None);
    }

    #[test]
    fn log_host_budget_excludes_only_attested_ordinary_mappings() {
        let log="load_tensors: CPU_Mapped model buffer size = 48847.16 MiB
load_tensors: CPU model buffer size = 16.50 MiB
sched_reserve: CUDA_Host compute buffer size = 32.00 MiB
load_tensors: CPU_Mapped file-backed lookup buffer size = 105471.89 MiB";
        assert_eq!(native::host_buffer_bytes(log,Some(51_219_961_720)),Some((48.5*1048576.) as u64));
        assert!(native::host_buffer_bytes(log,None).unwrap()>51_219_961_720);
    }

    #[test]
    fn adaptive_mmap_preserves_requested_args_and_rechecks_host_memory() {
        let prep=Prepared {expected_pipeline:None,expected_cpu_layers:0,host_model_mib:None,file_backed_model_bytes:None,gpu_model_mib:vec![],allocation_pci:vec![], state: PathBuf::new(), prompt:1024, generate:1024,
            ram:Some(("a".repeat(64),vec![14,8])),ram_mode:Some(("none".into(),8<<30)),recommended_context:None };
        let original=vec!["--fit".into(),"on".into(),"--ctx-size".into(),"262144".into(),
            "--cache-type-k".into(),"q8_0".into(),"--load-mode".into(),"mmap".into()];
        let mut args=original.clone();
        assert!(prep.apply_ram_args_with_host(&mut args,Some(7<<30)).is_err());
        assert_eq!(args,original);
        assert!(prep.apply_ram_args_with_host(&mut args,None).is_err());
        assert_eq!(args,original);
        prep.apply_ram_args_with_host(&mut args,Some(8<<30)).unwrap();
        assert!(args.windows(2).any(|a|a==["--load-mode","none"]));
        assert!(args.windows(2).any(|a|a==["--ctx-size","262144"]));
        assert!(args.windows(2).any(|a|a==["--cache-type-k","q8_0"]));
        assert!(args.windows(2).any(|a|a==["--tensor-split","14,8"]));
        let mut changed=original.clone();
        changed[7]="mlock".into();
        assert!(prep.apply_ram_args_with_host(&mut changed,Some(9<<30)).is_err());
        assert_eq!(changed[7],"mlock");
    }

    fn retained_test_budget()->RetainedProbeSpec {
        RetainedProbeSpec{devices:vec![
            RetainedDeviceBudget{name:"CUDA0".into(),pci:"0000:01:00.0".into(),dedicated_free:2_000_000_000},
            RetainedDeviceBudget{name:"CUDA1".into(),pci:"0000:11:00.0".into(),dedicated_free:2_000_000_000}
        ],refine_alignment:None,interactive:None}
    }

    fn retained_test_allocation()->Value {
        json!([
            {"name":"CUDA0","pci":"0000:01:00.0","modelBytes":1000000000,"contextBytes":200000000,"computeBytes":100000000},
            {"name":"CUDA1","pci":"0000:11:00.0","modelBytes":1000000000,"contextBytes":200000000,"computeBytes":100000000}
        ])
    }

    #[test]
    fn identical_kv_failure_is_reused_only_with_a_real_witness_and_no_better_resources() {
        let tmp=tempfile::tempdir().unwrap();
        let model=tmp.path().join("model.gguf");
        fixture_gguf(&model,"inkling2_loop");
        let candidate=|pipeline:Value|json!({"context":32768,"cacheK":"q8_0","cacheV":"f16","unified":true,"hostExtraBytes":0,"pipeline":pipeline});
        let plan:ContextBatchPlan=serde_json::from_value(json!({"schema":5,
            "args":["--model",model.to_str().unwrap(),"--parallel","1","--batch-size","512","--ubatch-size","256","--device","CUDA0,CUDA1"],
            "candidates":[candidate(Value::Null),candidate(json!(false))],"promptTokens":128,"probe":retained_test_budget()})).unwrap();
        let mut receipt:ContextBatchResult=serde_json::from_value(json!({"schema":5,"architecture":"inkling2_loop","nativeContext":1048576,
            "weightLoads":1,"weightSeconds":7.0,"promptTokens":128,"generatedTokens":16,"rows":[
                {"context":32768,"cacheK":"q8_0","cacheV":"f16","unified":true,"requestedPipeline":null,"status":"allocation_oom","kvAllocationFailure":true,
                 "initSeconds":0.1,"freeBefore":[1000000000,1000000000],"freeAfter":[1000000000,1000000000]},
                {"context":32768,"cacheK":"q8_0","cacheV":"f16","unified":true,"requestedPipeline":false,"status":"equivalent_kv_oom","freeBefore":[999000000,1000000000]}
            ]})).unwrap();
        assert_eq!(valid_context_batch(&receipt,&plan,2).validated_rows,2);
        receipt.rows[1].free_before=Some(vec![1000000001,1000000000]);
        assert_eq!(valid_context_batch(&receipt,&plan,2).validated_rows,1);
        receipt.rows[1].free_before=Some(vec![1000000000,1000000000]);
        receipt.rows[0].kv_allocation_failure=None;
        assert_eq!(valid_context_batch(&receipt,&plan,2).validated_rows,1);
    }

    #[test]
    fn measured_byte_bracket_proposes_a_real_boundary_probe_not_an_estimated_fit() {
        let tmp=tempfile::tempdir().unwrap();
        let model=tmp.path().join("model.gguf");fixture_gguf(&model,"inkling2_loop");
        let candidate=|context|json!({"context":context,"cacheK":"q8_0","cacheV":"f16","unified":true,"hostExtraBytes":0,"pipeline":false});
        let plan:ContextBatchPlan=serde_json::from_value(json!({"schema":5,
            "args":["--model",model.to_str().unwrap(),"--parallel","1","--batch-size","512","--ubatch-size","256","--device","CUDA0,CUDA1"],
            "candidates":[candidate(32768),candidate(65536)],"promptTokens":128,"probe":retained_test_budget()})).unwrap();
        let row=|context,status|json!({"context":context,"cacheK":"q8_0","cacheV":"f16","unified":true,"requestedPipeline":false,"pipeline":false,"status":status,
            "effectiveBatch":512,"effectiveUbatch":256,"allocation":retained_test_allocation()});
        let lo:ContextScreen=serde_json::from_value(row(32768,"screened")).unwrap();
        let mut hi:ContextScreen=serde_json::from_value(row(65536,"allocation_exceeds_dedicated")).unwrap();
        hi.allocation.as_mut().unwrap()[0].context_bytes=2_000_000_000;
        let mut rows=vec![lo,hi];
        let expected=32768+(700_000_000u64*32768/1_800_000_000/256*256) as u32;
        assert_eq!(retained_refinement_midpoint(&rows,256,&plan),Some((expected,Some(false))));
        rows[1].allocation.as_mut().unwrap()[0].projector_bytes=Some(1);
        assert_eq!(retained_refinement_midpoint(&rows,256,&plan),Some((49152,Some(false))));
    }

    #[test]
    fn vision_geometry_requires_actual_execution_and_nonvision_is_explicit() {
        assert!(!valid_projector_execution_geometry(Some(&json!({"visionSize":1280,"visionProbeTokens":0}))));
        assert!(!valid_projector_execution_geometry(Some(&json!({"effectiveUbatch":512}))));
        assert!(valid_projector_execution_geometry(Some(&json!({"visionSize":1280,"visionProbeTokens":1024}))));
        assert!(valid_projector_execution_geometry(Some(&json!({"visionSize":0,"visionProbeTokens":0}))));
    }

    #[test]
    fn deferred_ring_is_scheduling_only_and_requires_exact_earlier_ladder() {
        let tmp=tempfile::tempdir().unwrap();
        let model=tmp.path().join("model.gguf");
        fixture_gguf(&model,"inkling2_loop");
        let candidate=|context|json!({"context":context,"cacheK":"q8_0","cacheV":"f16",
            "unified":true,"hostExtraBytes":0,"pipeline":null});
        let mut plan:ContextBatchPlan=serde_json::from_value(json!({"schema":5,
            "args":["--model",model.to_str().unwrap(),"--parallel","1","--batch-size","512",
                "--ubatch-size","256","--device","CUDA0,CUDA1"],
            "candidates":[candidate(32768),candidate(16384),candidate(8192)],
            "promptTokens":128,"probe":retained_test_budget()})).unwrap();
        plan.probe.as_mut().unwrap().interactive=Some(InteractiveRequest{
            historical_contexts:vec![],prompt_tokens:256,generated_tokens:64,
            workload:[1024,1024],incumbent_seconds:None});
        let screen=|context|json!({"context":context,"cacheK":"q8_0","cacheV":"f16",
            "unified":true,"status":"screened","slotContext":context,"requestedPipeline":null,
            "pipeline":false,"effectiveBatch":512,"effectiveUbatch":256,
            "allocation":retained_test_allocation(),"hostAllocation":1,
            "initSeconds":0.1,"prefillSeconds":0.3,"decodeSeconds":0.3,"freeSeconds":0.02,
            "freeBefore":[1000000000,1000000000],"freeAllocated":[500000000,500000000],
            "freeExecuted":[400000000,400000000],"freeAfter":[1000000000,1000000000],"tokens":vec![1;16]});
        let deferred=|context|json!({"context":context,"cacheK":"q8_0","cacheV":"f16",
            "unified":true,"requestedPipeline":null,"status":"deferred_ring"});
        let mut receipt:ContextBatchResult=serde_json::from_value(json!({"schema":5,
            "architecture":"inkling2_loop","nativeContext":1048576,"weightLoads":1,
            "weightSeconds":7.0,"promptTokens":128,"generatedTokens":16,
            "rows":[screen(32768),screen(16384),deferred(8192)]})).unwrap();
        assert!(valid_context_batch(&receipt,&plan,2).issue.is_none());
        assert!(!retained_screen_fits(&receipt.rows[2],&[u64::MAX,u64::MAX],Some(u64::MAX)));
        receipt.rows[1]=serde_json::from_value(deferred(16384)).unwrap();
        assert_eq!(valid_context_batch(&receipt,&plan,2).validated_rows,1);
        receipt.rows[1]=serde_json::from_value(screen(16384)).unwrap();
        plan.probe.as_mut().unwrap().interactive.as_mut().unwrap().historical_contexts.push(8192);
        assert_eq!(valid_context_batch(&receipt,&plan,2).validated_rows,2);
        plan.probe.as_mut().unwrap().interactive.as_mut().unwrap().historical_contexts.clear();
        receipt.rows[2].decode_seconds=Some(0.01);
        assert_eq!(valid_context_batch(&receipt,&plan,2).validated_rows,2);
    }

    #[test]
    fn execution_oom_keeps_real_geometry_but_never_supplies_a_rate() {
        let tmp=tempfile::tempdir().unwrap();
        let model=tmp.path().join("model.gguf");
        fixture_gguf(&model,"inkling2_loop");
        let candidate=|context|json!({"context":context,"cacheK":"q8_0","cacheV":"f16",
            "unified":true,"hostExtraBytes":0,"pipeline":false});
        let plan:ContextBatchPlan=serde_json::from_value(json!({"schema":5,
            "args":["--model",model.to_str().unwrap(),"--parallel","1","--batch-size","512",
                "--ubatch-size","256","--device","CUDA0,CUDA1"],
            "candidates":[candidate(32768),candidate(65536),candidate(16384)],
            "promptTokens":128,"probe":retained_test_budget()})).unwrap();
        let screen=|context|json!({"context":context,"cacheK":"q8_0","cacheV":"f16",
            "unified":true,"status":"screened","slotContext":context,"requestedPipeline":false,
            "pipeline":false,"effectiveBatch":512,"effectiveUbatch":256,
            "allocation":retained_test_allocation(),"hostAllocation":1,
            "initSeconds":0.1,"prefillSeconds":0.3,"decodeSeconds":0.3,"freeSeconds":0.02,
            "freeBefore":[1000000000,1000000000],"freeAllocated":[500000000,500000000],
            "freeExecuted":[400000000,400000000],"freeAfter":[1000000000,1000000000],"tokens":vec![1;16]});
        let mut failure=screen(65536);
        failure["status"]=json!("execution_oom");
        for k in ["prefillSeconds","decodeSeconds","tokens"]{failure.as_object_mut().unwrap().remove(k);}
        let mut receipt:ContextBatchResult=serde_json::from_value(json!({"schema":5,
            "architecture":"inkling2_loop","nativeContext":1048576,"weightLoads":1,
            "weightSeconds":7.0,"promptTokens":128,"generatedTokens":16,
            "rows":[screen(32768),failure,screen(16384)]})).unwrap();
        let checked=valid_context_batch(&receipt,&plan,2);
        assert!(checked.issue.is_none(),"{:?}",checked.issue);
        assert_eq!(checked.validated_rows,3);
        assert_eq!(retained_refinement_midpoint(&receipt.rows,256,&plan),Some((49152,Some(false))));
        receipt.rows[1].tokens=Some(vec![1;16]);
        assert_eq!(valid_context_batch(&receipt,&plan,2).validated_rows,1);
    }

    #[test]
    fn live_heretic_retained_prefix_survives_global_memory_drift_and_fatal_refinement() {
        let tmp=tempfile::tempdir().unwrap();
        let model=tmp.path().join("model.gguf");
        fixture_gguf(&model,"inkling2_loop");
        let mut fixture:Value=serde_json::from_str(include_str!("../tests/fixtures/adaptive-retained-heretic-receipt.json")).unwrap();
        let mut plan:ContextBatchPlan=serde_json::from_value(fixture["request"].clone()).unwrap();
        let index=plan.args.iter().position(|a|a=="--model").unwrap()+1;
        plan.args[index]=model.to_string_lossy().into_owned();
        // Historical captures predate observed projector accounting and
        // cannot authorize a current placement. Preserve the source capture.
        let old:ContextBatchResult=serde_json::from_value(fixture["receipt"].clone()).unwrap();
        assert_eq!(valid_context_batch(&old,&plan,2).validated_rows,0);
        // Synthetic protocol fixture derived from the old geometry: the
        // small allocation is explicitly test data, not a historical receipt.
        for row in fixture["receipt"]["rows"].as_array_mut().unwrap(){
            if row.get("projectorGeometry").is_some(){
                row["projectorGeometry"]["visionSize"]=json!(1280);
                row["projectorGeometry"]["visionProbeTokens"]=json!(1024);
                row["projectorHostBytes"]=json!(1);
                row["hostAllocation"]=json!(row["hostAllocation"].as_u64().unwrap()+1);
                for a in row["allocation"].as_array_mut().unwrap(){a["projectorBytes"]=json!(0);}
            }
        }
        let receipt:ContextBatchResult=serde_json::from_value(fixture["receipt"].clone()).unwrap();
        assert_eq!(receipt.rows.len(),16);
        let validation=valid_context_batch(&receipt,&plan,2);
        assert!(validation.issue.is_none(),"{:?}",validation.issue);
        assert_eq!(validation.validated_rows,16);
        let first=&receipt.rows[0];
        assert_eq!(first.context,143360);
        let free=plan.probe.as_ref().unwrap().devices.iter().map(|d|d.dedicated_free).collect::<Vec<_>>();
        assert!(retained_screen_fits(first,&free,Some(u64::MAX)));
        assert!(!retained_screen_fits(first,&[free[0],1],Some(u64::MAX)));
        assert!(!retained_screen_fits(first,&free,None));
        let (mid,pipeline)=retained_refinement_midpoint(&receipt.rows,256,&plan).unwrap();
        assert_eq!(pipeline,Some(true));
        assert!(mid>104448 && mid<143360);
        // Corruption in a later row cannot authorize that row or its suffix,
        // and must not destroy previously verified allocation evidence.
        let mut bad:ContextBatchResult=serde_json::from_value(fixture["receipt"].clone()).unwrap();
        bad.rows[4].allocation.as_mut().unwrap()[0].pci="0000:ff:00.0".into();
        let checked=valid_context_batch(&bad,&plan,2);
        assert_eq!(checked.validated_rows,4);
        assert!(checked.issue.as_deref().unwrap().contains("device mismatch"));
        let mut alias:ContextBatchResult=serde_json::from_value(fixture["receipt"].clone()).unwrap();
        alias.rows[11].allocation.as_mut().unwrap()[0].compute_bytes+=1;
        let checked=valid_context_batch(&alias,&plan,2);
        assert_eq!(checked.validated_rows,11);
        assert!(checked.issue.as_deref().unwrap().contains("earlier Auto"));
    }

    #[test]
    fn retained_context_protocol_preserves_weights_and_validates_receipts() {
        let tmp = tempfile::tempdir().unwrap();
        let model = tmp.path().join("model.gguf");
        fixture_gguf(&model,"inkling2_loop");
        let mut launch = Launch {
            executable: tmp.path().join("llama-server.exe"), cwd: tmp.path().into(),
            path_env: None, cuda_visible_devices: None, state: tmp.path().join("state"),
            args: vec!["--model".into(), model.to_string_lossy().into_owned()],
        };
        launch.args.extend(["--ctx-size","8192","--parallel","4","--batch-size","2048",
            "--ubatch-size","512","--flash-attn","on","--load-mode","none","--split-mode","layer",
            "--fit","on","--no-warmup","--kv-unified","--cache-type-k","f16","--cache-type-v","f16"].map(str::to_owned));
        let candidates = vec![ContextCandidate { context: 32768, cache_k: "q8_0".into(), cache_v: "f16".into(), unified: true, host_extra_bytes: 1<<30, pipeline:None }];
        let devices = vec!["CUDA0".into(),"CUDA1".into()];
        let mut plan = retained_context_plan(&launch, &[14,8], &devices, &candidates,2048).unwrap();
        plan.probe=Some(retained_test_budget());
        assert_eq!(plan.candidates, candidates);
        assert!(retained_context_compatible(&plan.args,3840,true,1024));
        assert!(retained_context_compatible(&plan.args,1792,true,1024));
        assert!(!retained_context_compatible(&plan.args,1792,false,1024));
        assert!(retained_context_compatible(&plan.args,8192,false,1024));
        let mut clamped=candidates.clone();
        clamped.push(ContextCandidate{context:1792,..candidates[0].clone()});
        assert!(retained_context_plan(&launch,&[14,8],&devices,&clamped,1024).is_some());
        assert!(retained_context_plan(&launch,&[14,8],&devices,&candidates,1024).is_some());
        assert!(plan.args.windows(2).any(|a| a == ["--n-gpu-layers","22"]));
        assert!(plan.args.windows(2).any(|a| a == ["--load-mode","none"]));
        assert!(!plan.args.iter().any(|a| a == "--ctx-size" || a == "--cache-type-k"));
        let mut result: ContextBatchResult = serde_json::from_value(json!({
            "schema":5,"architecture":"inkling2_loop","nativeContext":1048576,"weightLoads":1,
            "weightSeconds":7.0,"promptTokens":2048,"generatedTokens":16,
            "rows":[{"context":32768,"cacheK":"q8_0","cacheV":"f16","unified":true,"status":"screened",
                "slotContext":32768,"initSeconds":0.1,"prefillSeconds":0.3,"decodeSeconds":0.3,"freeSeconds":0.02,
                "pipeline":false,"effectiveBatch":2048,"effectiveUbatch":512,"allocation":retained_test_allocation(),"hostAllocation":1,
                "freeBefore":[1000000000,1000000000],"freeAllocated":[500000000,500000000],
                "freeExecuted":[400000000,400000000],"freeAfter":[1000000000,1000000000],"tokens":vec![1;16]}]
        })).unwrap();
        assert!(valid_context_batch(&result,&plan,2).issue.is_none());
        result.rows[0].cache_v = "q8_0".into();
        assert!(valid_context_batch(&result,&plan,2).issue.is_some());
        result.rows[0].cache_v = "f16".into();
        result.rows[0].free_after = Some(vec![0,0]);
        assert!(valid_context_batch(&result,&plan,2).issue.is_none(), "global free telemetry is not an allocation proof");
        result.rows[0].allocation.as_mut().unwrap()[0].pci="0000:ff:00.0".into();
        assert_eq!(valid_context_batch(&result,&plan,2).validated_rows,0);
        result.rows[0].free_after=Some(vec![0]);
        assert!(valid_context_batch(&result,&plan,2).issue.is_some());
        assert!(retained_context_plan(&launch,&[14,8],&["CUDA0".into(),"CUDA0".into()],&candidates,2048).is_none());
        launch.args.extend(["--mmproj".into(),model.to_string_lossy().into_owned()]);
        let retained=retained_context_plan(&launch,&[14,8],&devices,&candidates,2048).unwrap();
        assert_eq!(retained.schema,5);
        assert_eq!(retained.prompt_tokens,Some(2048));
        assert!(retained.args.windows(2).any(|a|a[0]=="--mmproj" && a[1]==model.to_string_lossy()));
        let mut requested=candidates.clone();
        requested.push(ContextCandidate{context:65536,..candidates[0].clone()});
        let mut retained=retained_context_plan(&launch,&[14,8],&devices,&requested,2048).unwrap();
        retained.probe=Some(retained_test_budget());
        let mut projector_allocation=retained_test_allocation();
        for row in projector_allocation.as_array_mut().unwrap(){row["projectorBytes"]=json!(0);}
        let partial:ContextBatchResult=serde_json::from_value(json!({
            "schema":5,"architecture":"inkling2_loop","nativeContext":1048576,"weightLoads":1,
            "weightSeconds":7.0,"promptTokens":2048,"generatedTokens":16,"interrupted":"fatal_cuda_oom",
            "rows":[{"context":32768,"cacheK":"q8_0","cacheV":"f16","unified":true,"status":"screened",
                "projectorRetained":false,"projectorGeometry":{"effectiveUbatch":512,"visionSize":1280,"visionProbeTokens":1024},"projectorHostBytes":1,
                "slotContext":32768,"initSeconds":0.1,"prefillSeconds":0.3,"decodeSeconds":0.3,"freeSeconds":0.02,
                "pipeline":false,"effectiveBatch":2048,"effectiveUbatch":512,"allocation":projector_allocation,"hostAllocation":2,
                "freeBefore":[1000000000,1000000000],"freeAllocated":[500000000,500000000],"freeExecuted":[400000000,400000000],"freeAfter":[1000000000,1000000000],"tokens":vec![1;16]}]
        })).unwrap();
        assert!(valid_context_batch(&partial,&retained,2).issue.is_none());
        let mut partial=partial;
        partial.interrupted=Some("worker_error".into());
        assert!(valid_context_batch(&partial,&retained,2).issue.is_none());
        partial.interrupted=None;
        assert!(valid_context_batch(&partial,&retained,2).issue.is_some());
    }

    #[test]
    fn embedded_mtp_production_metadata_preserves_target_and_draft_geometry() {
        let tmp=tempfile::tempdir().unwrap();
        let model=tmp.path().join("model.gguf"); fixture_gguf(&model,"qwen35");
        let mut launch=Launch {executable:tmp.path().join("llama-server.exe"),cwd:tmp.path().into(),
            path_env:None,cuda_visible_devices:None,state:tmp.path().join("state"),
            args:vec!["--model".into(),model.to_string_lossy().into_owned()]};
        launch.args.extend(["--ctx-size","8192","--parallel","1","--batch-size","2048","--ubatch-size","512",
            "--flash-attn","on","--load-mode","mmap","--split-mode","layer","--fit","on","--no-warmup",
            "--kv-unified","--cache-type-k","q8_0","--cache-type-v","q8_0","--pipeline-parallelism","disabled",
            "--spec-type","draft-mtp","--spec-draft-n-max","2"].map(str::to_owned));
        let devices=vec!["CUDA0".into(),"CUDA1".into()];
        let plan=placement_estimate_plan(&launch,&[vec![42,24]],&devices).unwrap();
        assert_eq!(plan.placements.context,8192);
        assert_eq!(plan.placements.cache_k,"q8_0");
        assert_eq!(plan.placements.cache_v,"q8_0");
        assert!(plan.placements.unified);
        for pair in [["--spec-type","draft-mtp"],["--spec-draft-n-max","2"],["--pipeline-parallelism","disabled"]] {
            assert!(plan.args.windows(2).any(|a|a==pair));
        }
        let single=single_device_identity_plan(&launch).unwrap();
        assert_eq!(single.recommend.full_layers,0);
        assert!(single.recommend.splits.is_empty());
        assert!(single.args.windows(2).any(|a|a==["--spec-type","draft-mtp"]));
        let candidates=[ContextCandidate{context:8192,cache_k:"q8_0".into(),cache_v:"q8_0".into(),unified:true,host_extra_bytes:1,pipeline:None}];
        let mut plan=retained_context_plan(&launch,&[42,24],&devices,&candidates,1024).unwrap();
        plan.probe=Some(retained_test_budget());
        assert!(plan.args.windows(2).any(|a|a==["--spec-type","draft-mtp"]));
        let row=json!({"context":8192,"cacheK":"q8_0","cacheV":"q8_0","unified":true,"status":"screened",
            "slotContext":8192,"initSeconds":0.1,"prefillSeconds":0.3,"decodeSeconds":0.3,"freeSeconds":0.02,
            "pipeline":false,"draftPipeline":false,"requestedPipeline":null,"effectiveBatch":2048,"effectiveUbatch":512,
            "allocation":retained_test_allocation(),"hostAllocation":1,
            "freeBefore":[1000000000,1000000000],"freeAllocated":[500000000,500000000],
            "freeExecuted":[400000000,400000000],"freeAfter":[1000000000,1000000000],"tokens":vec![1;16],
            "mtp":{"sharedWeights":true,"draftContext":8192,"draftSlotContext":8192,"draftSlots":1,
                "draftCacheK":"f16","draftCacheV":"f16","proposed":10,"accepted":6}});
        let mut receipt=json!({"schema":5,"architecture":"qwen35","nativeContext":262144,
            "weightLoads":1,"weightSeconds":1.0,"promptTokens":1024,"generatedTokens":16,"rows":[row]});
        let valid=|r:&Value|valid_context_batch(&serde_json::from_value(r.clone()).unwrap(),&plan,2).issue.is_none();
        assert!(valid(&receipt));
        for (key,bad) in [("sharedWeights",json!(false)),("draftContext",json!(4096)),
            ("draftSlotContext",json!(4096)),("draftSlots",json!(2)),("draftCacheK",json!("q8_0")),
            ("proposed",json!(0)),("accepted",json!(11))] {
            let before=receipt["rows"][0]["mtp"][key].clone();
            receipt["rows"][0]["mtp"][key]=bad;
            assert!(!valid(&receipt),"{key}");
            receipt["rows"][0]["mtp"][key]=before;
        }
        receipt["rows"][0].as_object_mut().unwrap().remove("mtp");
        assert!(!valid(&receipt));
    }

    #[test]
    fn failed_trial_timing_preserves_startup_failure_and_cleanup() {
        let mut clock = TrialClock::new();
        clock.next("startup");
        clock.end(false);
        clock.next("cleanup");
        clock.end(true);
        let timing = clock.finish(false);
        assert_eq!(timing.phases.iter().map(|p| (p.name.as_str(), p.success)).collect::<Vec<_>>(),
            [("preflight", true), ("startup", false), ("cleanup", true)]);
        assert!(timing.total_seconds >= timing.phases.iter().map(|p| p.seconds).sum::<f64>());
        let legacy: Trial = serde_json::from_value(json!({"split":[15,10],"result":"failed","detail":null})).unwrap();
        assert!(legacy.timing.is_none() && legacy.reused_from_attempt.is_none());
    }

    #[test]
    fn last_calibration_timing_survives_cached_load_and_reused_evidence() {
        let dir = tempfile::tempdir().unwrap();
        let path = model_state_path(dir.path(), "last-calibration-timing", "model");
        let h = AttemptHandle::start(dir.path(), "model");
        h.record_phase("candidate_scan", Instant::now(), true);
        h.update(|a| {
            a.full_scan_failed = true;
            a.trials.push(Trial::measured(&[15,10], "failed", Some("out of memory".into()), TrialClock::new().finish(false)));
        });
        h.finish_preparation(Instant::now(), false);
        let first: Attempt = read_json(&path).unwrap();
        assert_eq!(first.id, h.id);
        assert_eq!(first.phases.last().unwrap().name, "preparation_total");
        assert!(!first.phases.last().unwrap().success);
        let warm = AttemptHandle::start(dir.path(), "model");
        warm.record_phase("identity_probe", Instant::now(), true);
        warm.update(|a| {
            let mut reused = first.trials[0].clone();
            reused.reused_from_attempt = Some(first.id.clone());
            a.trials.push(reused);
        });
        warm.finish_preparation(Instant::now(), true);
        let archived: Attempt = read_json(&path).unwrap();
        assert_eq!(archived.id, first.id);
        assert_eq!(attempt(dir.path(), "model").unwrap().id, warm.id);
    }

    fn test_memory(split: &[u32]) -> Vec<ObservedVram> {
        split.iter().map(|&layers| ObservedVram { start_free_bytes: 16*1024*1024*1024, min_free_bytes: if layers > 0 { 4*1024*1024*1024 } else { 16*1024*1024*1024 }, reserve_bytes: 1024*1024*1024 }).collect()
    }
    #[test]
    fn recovery_uses_candidate_specific_weight_bounds_and_actual_allocation_proof() {
        let tmp = tempfile::tempdir().unwrap();
        let h = AttemptHandle::start(tmp.path(), "model");
        let mib = 1048576u64;
        h.update(|a| {
            a.status = "no_feasible_placement".into();
            a.baseline = Some(vec![15,10]);
        });
        let candidate = AdaptiveCandidate{context:143360,split:vec![15,10],mmap:"none".into(),pipeline:Some(false)};
        let estimated = json!([
            {"name":"CUDA0","model":10000*mib,"context":3000*mib,"compute":2800*mib},
            {"name":"CUDA1","model":7000*mib,"context":2000*mib,"compute":1100*mib}
        ]);
        h.record_trial(&json!({"status":"failed","candidate":candidate,"reason":"invalid model shape",
            "estimated":estimated,"physicalFree":[15000*mib,9500*mib]})).unwrap();
        assert!(model_evidence(tmp.path(),"model")["nearMiss"].is_null());
        h.record_trial(&json!({"status":"failed","candidate":candidate,"reason":"cudaMalloc failed: out of memory",
            "estimated":estimated,"physicalFree":[15000*mib,9500*mib]})).unwrap();
        assert!(model_evidence(tmp.path(),"model")["nearMiss"].is_null());
        h.record_trial(&json!({"status":"actual_gpu_allocation_exceeds_physical_free","candidate":candidate,
            "requiredGpuBytesLowerBound":[15800*mib,10100*mib],"physicalFree":[15000*mib,9500*mib]})).unwrap();
        assert_eq!(model_evidence(tmp.path(),"model")["nearMiss"]["deficitBytes"],1398*mib);
        assert_eq!(model_evidence(tmp.path(),"model")["nearMiss"]["actualAllocationBound"],true);
        h.record_trial(&json!({"status":"known_weight_bound","candidate":candidate,
            "requiredModelBytes":[10000*mib,7000*mib],"physicalFree":[9700*mib,6800*mib]})).unwrap();
        let evidence=model_evidence(tmp.path(),"model");
        assert_eq!(evidence["nearMiss"]["deficitBytes"],500*mib);
        assert_eq!(evidence["nearMiss"]["weightBound"],true);
        h.update(|a| a.status="cancelled".into());
        assert!(model_evidence(tmp.path(),"model")["nearMiss"].is_null());
    }

    #[test]
    fn actual_mtp_overcommit_journals_physical_deficit_for_recovery() {
        let tmp = tempfile::tempdir().unwrap();
        let h = AttemptHandle::start(tmp.path(), "mtp");
        h.update(|a| {a.status="no_feasible_placement".into();a.baseline=Some(vec![64,2]);});
        let candidate=AdaptiveCandidate{context:8192,split:vec![64,2],mmap:"mmap".into(),pipeline:Some(false)};
        let devices=[(0,1,0,0),(0,17,0,0)];
        let free=BTreeMap::from([(devices[1],1062*1048576),(devices[0],15037*1048576)]);
        let mut o=crate::sidecar::RuntimePlacementObserver::default();
        for line in [
            "llama_prepare_model_devices: using device CUDA0 (GPU) (0000:01:00.0) - 15037 MiB free",
            "llama_prepare_model_devices: using device CUDA1 (GPU) (0000:11:00.0) - 9061 MiB free",
            "load_tensors: CUDA0 model buffer size = 8583.71 MiB",
            "load_tensors: CUDA1 model buffer size = 976.49 MiB",
            "load_tensors: actual layer split: total=66 CPU=0 CUDA0=64 CUDA1=2",
            "sched_reserve: CUDA1 compute buffer size = 2.90 MiB",
            "sched_reserve: actual pipeline parallelism: disabled context=AA",
            "creating MTP draft context against the target model",
            "llama_kv_cache: CUDA1 KV buffer size = 32.00 MiB",
            "sched_reserve: CUDA1 compute buffer size = 130.05 MiB",
            "sched_reserve: actual pipeline parallelism: disabled context=BB",
            "h_nextn_dev_alloc: CUDA1 h_nextn buffer size = 40.02 MiB",
            "sched_reserve: CUDA1 compute buffer size = 130.05 MiB",
            "sched_reserve: actual pipeline parallelism: disabled context=BB",
        ] {o.line(line);}
        assert!(h.verify_actual_gpu_allocation(&o.report,&devices,&candidate,&free,"readiness").unwrap_err().contains("1181.435"));
        let recovery=model_evidence(tmp.path(),"mtp")["nearMiss"].clone();
        assert_eq!(recovery["actualAllocationBound"],true);
        assert_eq!(recovery["deficitBytes"],(118.435_f64*1048576.).floor() as u64);
        assert_eq!(recovery["split"],json!([64,2]));
        assert_eq!(recovery["devices"][1]["device"],1);
        assert_eq!(recovery["devices"][1]["pci"],json!([0,17,0,0]));
        assert_eq!(recovery["devices"][1]["availableBytes"],1062*1048576u64);
        assert_eq!(recovery["devices"][1]["deficitBytes"],recovery["deficitBytes"]);
        assert_eq!(recovery["devices"][0]["deficitBytes"],0);
    }

    #[test]
    fn recommended_calibration_uses_the_approved_workload() {
        assert_eq!(benchmark_workload(262_144, &History::default()), [256, 64]);
        for slots in [1,4] {
            let contexts=adaptive_contexts(0,true,262_144,slots,&[],0);
            assert_eq!(contexts.first(),Some(&(262_144*slots)));
            assert_eq!(contexts.last(),Some(&(512*slots)));
            assert!(contexts.iter().all(|&c|c%(256*slots)==0 && sustained_context_fits(c,slots,INTERACTIVE_SHAPE)));
        }
    }

    #[test]
    fn interactive_selection_excludes_sustained_aggregate_and_partial_samples() {
        let make=|shape,id:&str| {
            let c=BenchmarkConditions{shape,before:BenchmarkEnvironment::default(),
                observed_pool:vec![],after:Some(BenchmarkEnvironment::default())};
            Rate{context:8192,split:vec![25],prefill_tps:500.,decode_tps:60.,samples:1,
                sample_pairs:vec![BenchmarkSample{id:id.into(),prefill_tps:500.,decode_tps:60.,conditions:c.clone()}],
                qualified:true,conditions:Some(c),memory:test_memory(&[25]),pipeline_parallelism:Some(false),
                host_model_mib:Some(1.),file_backed_model_bytes:None,gpu_model_mib:vec![1.],allocation_pci:vec![],
                allocated_gpu_mib_lower_bound:vec![],load_mode:None,host_required_bytes:None}
        };
        let interactive=make(INTERACTIVE_SHAPE,"interactive");
        let sustained=make(SUSTAINED_SHAPE,"sustained");
        assert!(interactive.selection_eligible() && interactive.is_qualified());
        assert!(sustained.valid_samples() && !sustained.selection_eligible() && !sustained.is_qualified());
        let mut aggregate=sustained.clone();
        aggregate.sample_pairs.clear();aggregate.samples=3;aggregate.conditions=None;
        assert!(aggregate.valid_samples() && !aggregate.selection_eligible());
        for shape in [[255,64],[256,63],[256,16],[256,65]] {
            let partial=make(shape,"partial");
            assert!(!partial.valid_samples() && !partial.selection_eligible());
        }
        let mut rows=vec![sustained,aggregate];
        merge_measurement_for_workload(&mut rows,interactive.clone(),[1024,1024]);
        assert_eq!(rows.len(),3);
        assert_eq!(rows.iter().filter(|r|r.selection_eligible()).count(),1);
        let mut incomplete=interactive.clone();
        incomplete.sample_pairs[0].conditions.after=None;
        assert!(!incomplete.selection_eligible());
    }

    #[test]
    fn full_gpu_refinement_transfers_one_layer_at_a_time() {
        let splits = split_neighbors(&[15, 10]);
        assert_eq!(splits,vec![vec![14,11],vec![16,9]]);
        assert_eq!(split_neighbors(&[25,0]),vec![vec![24,1]]);
        assert_eq!(proportional_split(25,&[60,40]),Some(vec![15,10]));
    }

    #[test]
    fn ram_refinement_reduces_residency_without_exhaustive_enumeration() {
        assert_eq!(residency_neighbors(&[15,10]),vec![vec![14,10],vec![15,9]]);
        assert!(residency_neighbors(&[0,1]).is_empty());
        assert_eq!(residency_neighbors(&[0,2]),vec![vec![0,1]]);
    }

    #[test]
    fn ram_candidates_are_distinct_and_reproduce_the_verified_layer_count() {
        assert!(residency_neighbors(&[14,10]).contains(&vec![14,9]));
        let prep = Prepared {expected_pipeline:None,expected_cpu_layers:0,host_model_mib:None,file_backed_model_bytes:None,gpu_model_mib:vec![],allocation_pci:vec![], state: PathBuf::new(), prompt: 1024, generate: 1024, ram: Some(("a".repeat(64), vec![14,9])), ram_mode: None,recommended_context:None };
        let mut args = vec!["--ctx-size".into(),"262144".into(),"--fit".into(),"on".into(),"--kv-unified".into()];
        prep.apply_ram_args(&mut args).unwrap();
        assert_eq!(args, ["--ctx-size","262144","--fit","off","--kv-unified","--n-gpu-layers","23","--tensor-split","14,9","--fit-target","0"]);
        assert_eq!(prep.environment()[0].1, "0");
    }

    #[test]
    fn observed_vram_requires_actual_residency() {
        let observed = ObservedVram { start_free_bytes: 9500, min_free_bytes: 1200, reserve_bytes: 1024 };
        assert!(observed.valid(10));
        assert!(ObservedVram { min_free_bytes: 1000, ..observed.clone() }.valid(10));
        assert!(ObservedVram { min_free_bytes: 0, ..observed.clone() }.valid(10));
        assert!(!ObservedVram { min_free_bytes: 9501, ..observed.clone() }.valid(10));
        assert!(!ObservedVram { min_free_bytes: 9500, ..observed.clone() }.valid(10));
        assert!(ObservedVram { start_free_bytes: 0, min_free_bytes: 0, ..observed }.valid(0));
    }
    use super::*;
    #[cfg(windows)]
    #[test]
    fn atomic_evidence_update_retries_a_temporary_sharing_violation() {
        use std::os::windows::fs::OpenOptionsExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("receipt.json");
        write_json(&path, &json!({"value": "old"})).unwrap();
        // Permit readers/writers, but not deletion/replacement while held.
        let hold = OpenOptions::new().read(true).share_mode(3).open(&path).unwrap();
        let release = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(125));
            drop(hold);
        });
        write_json(&path, &json!({"value": "new"})).unwrap();
        release.join().unwrap();
        assert_eq!(read_json::<Value>(&path).unwrap()["value"], "new");
    }

    #[test]
    fn interrupted_trial_evidence_survives_the_next_model_attempt() {
        let dir = tempfile::tempdir().unwrap();
        let first = AttemptHandle::try_start(dir.path(), "model").unwrap();
        first.status("calibrating");
        first.record_trial(&json!({"phase":"allocation","context":143360})).unwrap();
        let second = AttemptHandle::try_start(dir.path(), "model").unwrap();
        second.reason("cancelled", "user cancelled");
        let first_record: Attempt = read_json(&first.archive_dir().join("attempt.json")).unwrap();
        assert_eq!(first_record.status, "interrupted");
        let trial: Value = serde_json::from_slice(&fs::read(first.archive_dir().join("trials.jsonl")).unwrap()).unwrap();
        assert_eq!(trial["trial"]["context"], 143360);
        assert_eq!(attempt(dir.path(), "model").unwrap().id, second.id);
        assert_eq!(read_json::<Attempt>(&second.archive_dir().join("attempt.json")).unwrap().status, "cancelled");
    }
    #[test]
    fn workload_learning_is_bounded_and_uses_processed_tokens() {
        let dir = tempfile::tempdir().unwrap();
        let key = "a".repeat(64);
        assert_eq!(estimate(8192, &History::default()), [1024, 1024]);
        assert_eq!(benchmark_workload(8192, &History::default()), [256, 64]);
        assert_eq!(benchmark_workload(256, &History::default()), [256, 64]);
        for i in 0..40 {
            record(dir.path(), &key, [i, 64]);
        }
        let h = history(dir.path(), &key);
        assert_eq!(h.total, 40);
        assert_eq!(h.requests.len(), 32);
        assert_eq!(estimate(8192, &h), [24, 64]);
        assert_eq!(benchmark_workload(8192,&h),[256,64]);
    }
    #[test]
    fn observer_rejects_incomplete_and_inconsistent_timings() {
        let dir = tempfile::tempdir().unwrap();
        let key = "a".repeat(64);
        let mut obs = Observer::new(dir.path().into(),key.clone());
        obs.line(&format!("calibration cache fingerprint {}", "b".repeat(64)));
        obs.line("slot print_timing: id 0 | task 1 | prompt eval time = 1.0 ms / 100 tokens");
        obs.line("slot print_timing: id 0 | task 1 | eval time = 1.0 ms / 20 tokens");
        obs.line("slot print_timing: id 0 | task 1 | total time = 2.0 ms / 119 tokens");
        assert_eq!(history(dir.path(), &key).total, 0);
        obs.line("slot print_timing: id 0 | task 2 | prompt eval time = 1.0 ms / 0 tokens");
        obs.line("slot print_timing: id 0 | task 2 | eval time = 1.0 ms / 40 tokens");
        obs.line("slot print_timing: id 0 | task 2 | total time = 2.0 ms / 40 tokens");
        assert_eq!(
            history(dir.path(), &key).requests,
            VecDeque::from([[0, 40]])
        );
    }
    #[test]
    fn conservative_eligibility_preserves_explicit_settings() {
        let dir = tempfile::tempdir().unwrap();
        let model = dir.path().join("model.gguf");
        File::create(&model).unwrap();
        let args = vec![
            "--model".into(),
            model.to_string_lossy().into_owned(),
            "--ctx-size".into(),
            "8192".into(),
            "--parallel".into(),
            "1".into(),
            "--fit".into(),
            "on".into(),
            "--no-perf".into(),
        ];
        assert!(eligible(&args, false).is_some());
        assert!(eligible(&args, true).is_none());
        for extra in [
            ["--tensor-split", "1,0"],
            ["--mmproj", "projector"],
            ["--host", "0.0.0.0"],
            ["--n-gpu-layers", "10"],
            ["--spec-type", "mtp"],
            ["--n-gpu-layers", "all"],
        ] {
            let mut a = args.clone();
            a.extend(extra.map(str::to_owned));
            assert!(eligible(&a, false).is_none());
        }
    }
    #[test]
    fn evidence_and_recalibration_are_model_scoped_and_preserve_saved_data() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        let a = AttemptHandle::start(state, "repo/a.gguf");
        let b = AttemptHandle::start(state, "repo/a_gguf");
        let key = "a".repeat(64);
        let conditions=BenchmarkConditions{shape:INTERACTIVE_SHAPE,before:BenchmarkEnvironment::default(),observed_pool:vec![],after:Some(BenchmarkEnvironment::default())};
        let p = Profile {searched_min_context:0,full_layers:25,searched_free:vec![], searched_policy:None, schema: 3, key: key.clone(), prompt_tokens: 2048, generated_tokens: 128,
            rows: vec![Rate {context:8192,pipeline_parallelism:Some(false),host_model_mib:Some(0.),file_backed_model_bytes:None,gpu_model_mib:vec![1.,1.], allocation_pci:vec![], allocated_gpu_mib_lower_bound:vec![], split: vec![16, 9], prefill_tps: 100., decode_tps: 20., samples: 1,sample_pairs:vec![BenchmarkSample{id:"first".into(),prefill_tps:100.,decode_tps:20.,conditions:conditions.clone()}],qualified:false,conditions:Some(conditions.clone()), memory: test_memory(&[16, 9]), load_mode: None, host_required_bytes: None },
                       Rate {context:8192,pipeline_parallelism:Some(false),host_model_mib:Some(0.),file_backed_model_bytes:None,gpu_model_mib:vec![1.,1.], allocation_pci:vec![], allocated_gpu_mib_lower_bound:vec![], split: vec![25, 0], prefill_tps: 120., decode_tps: 30., samples: 1,sample_pairs:vec![BenchmarkSample{id:"second".into(),prefill_tps:120.,decode_tps:30.,conditions:conditions.clone()}],qualified:false,conditions:Some(conditions), memory: test_memory(&[25, 0]), load_mode: None, host_required_bytes: None }],
            expanded: true, observed_at: 0, calibration_seconds: Some(32.) };
        let path = state.join("profiles").join(format!("{key}.json"));
        write_json(&path, &p).unwrap();
        a.update(|r| { r.key = Some(key.clone()); r.context = Some(8192); r.workload = Some([2048, 128]); });
        a.status("cache_reused");
        a.update(|r|{r.selected=Some(vec![25,0]);r.selection_source=Some("measured".into());});
        let mut observer = Observer::new(state.into(),key.clone());
        observer.line(&format!("common_fit_graph_placement: calibration cache fingerprint {}", "b".repeat(64)));
        observer.line("common_fit_graph_placement: graph placement retained stock fitter");
        a.ready();
        record(state, &key, [512, 64]);
        let evidence = model_evidence(state, "repo/a.gguf");
        assert_eq!(evidence["attempt"]["selected"], json!([25, 0]));
        assert_eq!(evidence["attempt"]["selectionSource"], "measured");
        assert!(evidence["attempt"]["fitSeconds"].is_null());
        assert_eq!(evidence["attempt"]["ready"], true);
        assert_eq!(evidence["estimatedWorkload"], json!([512, 64]));
        assert_eq!(evidence["calibration"]["rows"][1]["decode_tps"], 30.);
        assert!(model_evidence(state, "repo/a_gguf")["calibration"].is_null());
        request_recalibration(state, "repo/a.gguf").unwrap();
        assert_eq!(model_evidence(state, "repo/a.gguf")["recalibrationRequested"], true);
        assert_eq!(model_evidence(state, "repo/a_gguf")["recalibrationRequested"], false);
        assert!(profile(state, &key).is_some());
        let newer = AttemptHandle::start(state, "repo/a.gguf");
        newer.status("unsupported_runtime");
        a.status("calibrated"); // A stale observer cannot overwrite a newer attempt.
        assert_eq!(model_evidence(state, "repo/a.gguf")["attempt"]["status"], "unsupported_runtime");
        b.status("unsupported_configuration");
        let _lock = try_lock(&state.join("locks/calibration.lock")).unwrap();
        assert!(request_recalibration(state, "repo/a.gguf").is_err());
    }
    #[test]
    fn malformed_profile_is_rejected_and_lock_is_exclusive() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path();
        let key = "a".repeat(64);
        let path = state.join("locks/calibration.lock");
        let lock = try_lock(&path).unwrap();
        assert!(try_lock(&path).is_none());
        drop(lock);
        assert!(try_lock(&path).is_some());
        fs::create_dir_all(state.join("profiles")).unwrap();
        fs::write(
            state.join("profiles").join(format!("{key}.json")),
            "{\"schema\":1}",
        )
        .unwrap();
        assert!(profile(state, &key).is_none());
    }
    #[test]
    fn capability_requires_matching_binary_hashes() {
        let dir = tempfile::tempdir().unwrap();
        let cwd = dir.path().to_path_buf();
        let launch = Launch {
            executable: cwd.join("llama-server.exe"),
            cwd: cwd.clone(),
            path_env: None,
            cuda_visible_devices: None,
            args: vec![],
            state: cwd.join("state"),
        };
        assert!(!runtime_supported(&launch));
        let mut files = HashMap::new();
        for n in [
            "llama-common.dll",
            "llama-server-impl.dll",
            "llama-server.exe",
        ] {
            fs::write(cwd.join(n), n).unwrap();
            files.insert(n, hash_file(&cwd.join(n)).unwrap());
        }
        write_json(
            &cwd.join("placement-management.json"),
            &json!({"schema":1,"protocol":PROTOCOL,"files":files}),
        )
        .unwrap();
        assert_eq!(runtime_supported(&launch), cfg!(windows));
        fs::write(cwd.join("llama-common.dll"), "changed").unwrap();
        assert!(!runtime_supported(&launch));
    }
}
