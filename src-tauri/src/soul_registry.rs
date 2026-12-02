// ---------------------------------------------------------------------------
// Soul registry command surface (Cave Workshop → Souls section).
//
// Disk truth only: prompt markdown lives in cavemen/ (boot/CAVEMAN.md for the
// main agent), manifests in config/souls/. Every list call re-reads disk after
// running the idempotent seeder, so hand-placed cavemen/*.md files are adopted
// with a generated manifest exactly like at bootstrap (owner decision
// 2026-06-04: never overwrite, only create missing).
//
// WS2 invariant carried into editing: a manifest's tools may never exceed the
// capability matrix's all_permitted_tools for souls the matrix knows. Custom
// souls (no matrix entry) keep their manifest tools as their own ceiling.
// ---------------------------------------------------------------------------

use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
    soul_capability_matrix::all_permitted_tools,
    soul_defaults::{
        atomic_write, ensure_seeded, manifest_path, read_manifest, write_manifest, SoulManifest,
    },
    sessions::PersistedModelBinding,
};
use serde::{Deserialize, Serialize};
use std::{collections::{BTreeMap, HashSet}, fs, path::PathBuf, sync::{Mutex, OnceLock}};
use tauri::State;

use sha2::{Digest, Sha256};
pub const CAVEMAN_ID: &str = "CAVEMAN";
const MAIN_SOULS: &[(&str, &str, &str)] = &[
    ("CAVEMAN", "CAVEMAN.md", "The soul the main agent runs on. Baseline voice, method, and boundaries; worker souls inherit its posture."),
    ("AGENTIC_CAVEMAN", "AGENTIC_CAVEMAN.md", "Agentic Caveman's orchestration identity and operating method."),
    ("CODE_DWELLER", "CODE_DWELLER.md", "Code Dweller's main-agent coding identity and operating method."),
];

fn main_prompt(id: &str) -> Option<&'static str> {
    MAIN_SOULS.iter().find(|(key, _, _)| *key == id).map(|(_, file, _)| *file)
}

pub(crate) fn main_id_for_mode(mode: Option<&str>) -> &'static str {
    match mode {
        Some("agentic") => "AGENTIC_CAVEMAN",
        Some("code") => "CODE_DWELLER",
        _ => CAVEMAN_ID,
    }
}

pub(crate) fn main_disabled_tool_names(paths: &CodeDwellerPaths, id: &str) -> Result<Vec<String>, String> {
    main_disabled_tools(paths, id).map_err(|e| format!("{e:?}"))
}

/// Main agents have no worker capability-matrix entry. Their ceiling is the
/// REACHABLE portion of the registered tool schema (direct chat, on-demand
/// discovery, bounded resume, and connected MCP), rather than internal-only
/// registry entries that the chat tool loop never offers.
fn main_permitted_tools() -> Vec<String> {
    let registered: std::collections::HashSet<String> =
        crate::tools::registry().into_iter().map(|tool| tool.name).collect();
    let mut tools = crate::tools::default_chat_tool_names();
    for family in crate::tools::CAVE_STATIC_TOOL_FAMILIES {
        if let Some(names) = crate::tools::cave_tool_family_names(family) {
            tools.extend(names.iter().map(|name| (*name).to_string()));
        }
    }
    tools.extend(crate::tools::resume_verification_tool_names());
    tools.push("plan_task_update".into());
    tools.extend(crate::mcp::mcp_tool_definitions().into_iter().map(|tool| tool.name));
    tools.retain(|name| registered.contains(name));
    tools.sort();
    tools.dedup();
    tools
}

fn main_tool_config_path(paths: &CodeDwellerPaths, id: &str) -> CommandResult<PathBuf> {
    if main_prompt(id).is_none() {
        return Err(registry_err(format!("{id} is not a main-agent Soul")));
    }
    Ok(paths.config.join("main-soul-tools").join(format!("{id}.json")))
}

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct MainToolConfig {
    /// A denylist preserves the old full-toolset behavior and automatically
    /// offers new registry schemas without re-enabling any disabled names.
    disabled_tools: Vec<String>,
}

fn main_disabled_tools(paths: &CodeDwellerPaths, id: &str) -> CommandResult<Vec<String>> {
    let file = main_tool_config_path(paths, id)?;
    if !file.exists() { return Ok(Vec::new()); }
    let bytes = fs::read(&file).map_err(|e| registry_err(format!("read main Soul tools: {e}")))?;
    let config: MainToolConfig = serde_json::from_slice(&bytes)
        .map_err(|e| registry_err(format!("invalid main Soul tools for {id}: {e}")))?;
    Ok(config.disabled_tools)
}

pub(crate) fn main_tool_is_enabled(paths: &CodeDwellerPaths, id: &str, tool: &str) -> Result<bool, String> {
    main_disabled_tools(paths, id).map(|disabled| !disabled.iter().any(|name| name == tool))
        .map_err(|e| format!("{e:?}"))
}

pub(crate) fn main_tools_filter(paths: &CodeDwellerPaths, id: &str, names: &mut Vec<String>) -> Result<(), String> {
    let disabled = main_disabled_tools(paths, id).map_err(|e| format!("{e:?}"))?;
    names.retain(|name| !disabled.iter().any(|entry| entry == name));
    Ok(())
}

fn save_main_tools(paths: &CodeDwellerPaths, id: &str, tools: Vec<String>) -> CommandResult<()> {
    let permitted = main_permitted_tools();
    if let Some(unknown) = tools.iter().find(|tool| !permitted.contains(tool)) {
        return Err(registry_err(format!("unknown tool schema {unknown:?} for {id}")));
    }
    let disabled_tools = permitted.into_iter().filter(|name| !tools.contains(name)).collect();
    let path = main_tool_config_path(paths, id)?;
    let contents = serde_json::to_vec_pretty(&MainToolConfig { disabled_tools })
        .map_err(|e| registry_err(format!("encode main Soul tools: {e}")))?;
    atomic_write(&path, &contents)
}

/// Souls the task pipeline depends on structurally (intake triage and the
/// structural lanes). Editable, but never disabled or deleted from the Workshop.
const STRUCTURAL_SOULS: &[&str] = &[];

fn registry_err(message: String) -> CommandError {
    CommandError::SoulRegistryFailed(message)
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SoulModelPreference {
    pub model_binding: PersistedModelBinding,
    pub reasoning_effort: Option<String>,
}

/// Match Pulse's bounded ranked model routing without assigning a role to a Soul.
const MAX_SOUL_MODEL_PREFERENCES: usize = 32;

#[derive(Deserialize)]
#[serde(untagged)]
enum StoredSoulModelPreferences {
    Ranked(Vec<SoulModelPreference>),
    LegacySingle(SoulModelPreference),
}

fn model_preferences_path(paths: &CodeDwellerPaths) -> PathBuf {
    paths.config.join("soul-model-preferences.json")
}

fn model_preferences_mutex() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn read_model_preferences(paths: &CodeDwellerPaths) -> CommandResult<BTreeMap<String, Vec<SoulModelPreference>>> {
    let path = model_preferences_path(paths);
    if !path.exists() { return Ok(BTreeMap::new()); }
    let bytes = fs::read(&path)
        .map_err(|error| registry_err(format!("read Soul model preferences: {error}")))?;
    let stored: BTreeMap<String, StoredSoulModelPreferences> = serde_json::from_slice(&bytes)
        .map_err(|error| registry_err(format!("invalid Soul model preferences: {error}")))?;
    // Older installations stored one object per Soul. A save rewrites every
    // entry into the ordered-array format without losing existing selections.
    Ok(stored.into_iter().map(|(id, entry)| {
        let ranked = match entry {
            StoredSoulModelPreferences::Ranked(ranked) => ranked,
            StoredSoulModelPreferences::LegacySingle(single) => vec![single],
        };
        (id, ranked)
    }).collect())
}

fn view_model_preferences(paths: &CodeDwellerPaths, soul_id: &str) -> CommandResult<Vec<SoulModelPreference>> {
    Ok(read_model_preferences(paths)?.remove(soul_id).unwrap_or_default())
}

pub(crate) fn soul_model_preferences(
    paths: &CodeDwellerPaths,
    soul_id: &str,
) -> CommandResult<Vec<SoulModelPreference>> {
    let preferences = view_model_preferences(paths, soul_id)?;
    if preferences.is_empty() { return Ok(Vec::new()); }
    validate_model_soul_id(soul_id)?;
    if main_prompt(soul_id).is_none() { load_manifest(paths, soul_id)?; }
    // A valid local pre-pick can become invalid after the user edits its
    // launch profile or replaces the GGUF. Refuse to seed a new session/run
    // from stale proof rather than silently using 4K/CPU defaults. This is a
    // read-only validation and never launches the model.
    validate_model_preferences(paths, &preferences)?;
    Ok(preferences)
}

fn validate_model_soul_id(id: &str) -> CommandResult<()> {
    if id.is_empty() || id.len() > 96
        || !id.chars().all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_')
    {
        return Err(registry_err(format!("invalid Soul id: {id:?}")));
    }
    Ok(())
}

fn validate_model_preference(paths: &CodeDwellerPaths, preference: &SoulModelPreference) -> CommandResult<()> {
    let binding = &preference.model_binding;
    if !matches!(binding.kind.as_str(), "local" | "frontier" | "api_key" | "subscription")
        || binding.model_id.trim().is_empty()
        || (binding.kind != "local" && binding.provider_id.trim().is_empty())
    {
        return Err(registry_err("invalid Soul model binding".into()));
    }
    if preference.reasoning_effort.as_deref().is_some_and(|value| value.trim().is_empty() || value.len() > 64) {
        return Err(registry_err("invalid Soul reasoning effort".into()));
    }
    if binding.kind == "local" {
        let status = crate::model_profiles::local_model_prepick_status(paths, &binding.model_id)
            .map_err(|_| registry_err(format!(
                "Local model {} cannot be verified. Check it in Model Control Center.", binding.model_id,
            )))?;
        if !status.ready {
            let explanation = match status.reason.as_deref() {
                Some("model_missing") => "is missing its local model file",
                Some("profile_missing") => "has no saved load profile",
                Some("profile_changed") => "has profile settings that have not successfully loaded",
                Some("invalid_profile") => "has an invalid load profile",
                _ => "has not successfully loaded once",
            };
            return Err(registry_err(format!(
                "Local model {} {explanation}. Load it successfully in Model Control Center before selecting it for a Soul.",
                binding.model_id,
            )));
        }
        if status.context_max != Some(binding.context_max) {
            return Err(registry_err(format!(
                "Local model {} has changed its validated context. Select the model again in the Soul card to use its saved profile.",
                binding.model_id,
            )));
        }
    }
    Ok(())
}

fn validate_model_preferences(paths: &CodeDwellerPaths, preferences: &[SoulModelPreference]) -> CommandResult<()> {
    if preferences.len() > MAX_SOUL_MODEL_PREFERENCES {
        return Err(registry_err(format!("Soul model fallback list cannot exceed {MAX_SOUL_MODEL_PREFERENCES} models")));
    }
    let mut identities = HashSet::new();
    for preference in preferences {
        validate_model_preference(paths, preference)?;
        let model = &preference.model_binding;
        if !identities.insert((&model.kind, &model.provider_id, &model.model_id)) {
            return Err(registry_err(format!("duplicate Soul model: {}", model.model_id)));
        }
    }
    Ok(())
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SoulView {
    pub id: String,
    pub display_name: String,
    pub description: String,
    pub prompt_file: String,
    pub prompt_exists: bool,
    pub tags: Vec<String>,
    pub tools: Vec<String>,
    /// The complete set this soul may ever hold. Tools dropdown offers exactly
    /// this; saving a manifest with anything outside it is rejected.
    pub permitted_tools: Vec<String>,
    pub memory_access: bool,
    pub enabled: bool,
    pub canonical: bool,
    pub structural: bool,
    pub active_version: String,
    pub active_version_name: String,
    pub model_preferences: Vec<SoulModelPreference>,
    /// Backwards-compatible first choice for existing clients.
    pub model_preference: Option<SoulModelPreference>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SoulPromptView {
    pub id: String,
    pub path: String,
    pub content: String,
    pub exists: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SoulVersion {
    pub id: String,
    pub name: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SoulVersionsView {
    pub soul_id: String,
    pub active_version: String,
    pub versions: Vec<SoulVersion>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct SoulVersionIndex {
    active_version: String,
    versions: Vec<SoulVersion>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SoulManifestPatch {
    pub description: Option<String>,
    pub tags: Option<Vec<String>>,
    pub tools: Option<Vec<String>>,
    pub memory_access: Option<bool>,
    pub enabled: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SoulCreateInput {
    pub name: String,
    pub description: Option<String>,
}

/// Prompt file names come from manifests users can hand-edit; keep resolution
/// inside cavemen/ no matter what the manifest says.
fn safe_prompt_file(name: &str) -> CommandResult<String> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.contains('/')
        || trimmed.contains('\\')
        || trimmed.contains("..")
    {
        return Err(registry_err(format!("invalid prompt file name: {name:?}")));
    }
    Ok(trimmed.to_string())
}

fn prompt_path_for(
    paths: &CodeDwellerPaths,
    id: &str,
    prompt_file: &str,
) -> CommandResult<PathBuf> {
    if let Some(file) = main_prompt(id) {
        return Ok(paths.boot.join(file));
    }
    Ok(paths.cavemen.join(safe_prompt_file(prompt_file)?))
}

fn load_manifest(paths: &CodeDwellerPaths, id: &str) -> CommandResult<SoulManifest> {
    let path = manifest_path(&paths.souls, id);
    if !path.exists() {
        return Err(registry_err(format!("unknown soul: {id}")));
    }
    read_manifest(&path, id).ok_or_else(|| registry_err(format!("unreadable manifest: {id}")))
}


#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct StrictManifestSnapshot {
    pub(crate) tools: Vec<String>,
    pub(crate) fingerprint: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum StrictManifestSnapshotError {
    Missing { soul_id: String, path: PathBuf },
    Unreadable { soul_id: String, path: PathBuf },
}

impl std::fmt::Display for StrictManifestSnapshotError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Missing { soul_id, path } => write!(
                formatter,
                "authoritative manifest for {soul_id} is missing: {}",
                path.display()
            ),
            Self::Unreadable { soul_id, path } => write!(
                formatter,
                "authoritative manifest for {soul_id} is unreadable: {}",
                path.display()
            ),
        }
    }
}

impl std::error::Error for StrictManifestSnapshotError {}

fn manifest_authority_fingerprint(manifest: &SoulManifest) -> String {
    let mut tags = manifest.tags.clone();
    tags.sort();
    tags.dedup();
    let mut tools = manifest.tools.clone();
    tools.sort();
    tools.dedup();
    let mut seen_tools = manifest.seen_tools.clone();
    seen_tools.sort();
    seen_tools.dedup();

    let canonical = serde_json::json!({
        "id": manifest.id,
        "displayName": manifest.display_name,
        "promptFile": manifest.prompt_file,
        "description": manifest.description,
        "tags": tags,
        "tools": tools,
        "seenTools": seen_tools,
        "memoryAccess": manifest.memory_access,
        "enabled": manifest.enabled,
    });
    let digest = Sha256::digest(
        serde_json::to_vec(&canonical).expect("serializing a soul manifest fingerprint cannot fail"),
    );
    format!("{digest:x}")
}

/// Strict, fail-closed view of the user's configured soul authority for leases.
///
/// This API never restores the matrix ceiling when the authoritative manifest is
/// missing or unreadable. The returned tool set is the current matrix/manifest
/// intersection and is deterministically ordered so it can be persisted in a run
/// capability lease.
pub(crate) fn strict_manifest_snapshot(
    paths: &CodeDwellerPaths,
    soul_id: &str,
) -> Result<StrictManifestSnapshot, StrictManifestSnapshotError> {
    let path = manifest_path(&paths.souls, soul_id);
    if !path.exists() {
        return Err(StrictManifestSnapshotError::Missing {
            soul_id: soul_id.to_string(),
            path,
        });
    }
    let manifest = read_manifest(&path, soul_id).ok_or_else(|| {
        StrictManifestSnapshotError::Unreadable {
            soul_id: soul_id.to_string(),
            path: path.clone(),
        }
    })?;

    let mut tools: Vec<String> = all_permitted_tools(soul_id)
        .into_iter()
        .filter(|tool| manifest.tools.iter().any(|configured| configured == tool))
        .map(str::to_string)
        .collect();
    tools.sort();
    tools.dedup();

    Ok(StrictManifestSnapshot {
        tools,
        fingerprint: manifest_authority_fingerprint(&manifest),
    })
}

fn permitted_tools_for(manifest: &SoulManifest) -> Vec<String> {
    let from_matrix = all_permitted_tools(&manifest.id);
    if !from_matrix.is_empty() {
        return from_matrix.iter().map(ToString::to_string).collect();
    }
    // Custom soul the matrix doesn't know: its manifest is its own ceiling.
    manifest.tools.clone()
}

fn view_for_manifest(paths: &CodeDwellerPaths, manifest: &SoulManifest) -> CommandResult<SoulView> {
    let prompt_exists = prompt_path_for(paths, &manifest.id, &manifest.prompt_file)
        .map(|path| path.exists())
        .unwrap_or(false);
    let model_preferences = view_model_preferences(paths, &manifest.id)?;
    Ok(SoulView {
        id: manifest.id.clone(),
        display_name: manifest.display_name.clone(),
        description: manifest.description.clone(),
        prompt_file: manifest.prompt_file.clone(),
        prompt_exists,
        tags: manifest.tags.clone(),
        tools: manifest.tools.clone(),
        permitted_tools: permitted_tools_for(manifest),
        memory_access: manifest.memory_access,
        enabled: manifest.enabled,
        canonical: false,
        structural: STRUCTURAL_SOULS.contains(&manifest.id.as_str()),
        active_version: active_version_for(paths, &manifest.id),
        active_version_name: active_version_name_for(paths, &manifest.id),
        model_preference: model_preferences.first().cloned(),
        model_preferences,
    })
}

fn main_soul_view(paths: &CodeDwellerPaths, id: &str, file: &str, description: &str) -> CommandResult<SoulView> {
    let permitted_tools = main_permitted_tools();
    let mut tools = permitted_tools.clone();
    main_tools_filter(paths, id, &mut tools).map_err(registry_err)?;
    let model_preferences = view_model_preferences(paths, id)?;
    Ok(SoulView {
        id: id.to_string(),
        display_name: file.to_string(),
        description: description.to_string(),
        prompt_file: file.to_string(),
        prompt_exists: paths.boot.join(file).exists(),
        tags: vec!["canon".to_string()],
        tools,
        permitted_tools,
        memory_access: true,
        enabled: true,
        canonical: true,
        structural: true,
        active_version: active_version_for(paths, id),
        active_version_name: active_version_name_for(paths, id),
        model_preference: model_preferences.first().cloned(),
        model_preferences,
    })
}

fn list_inner(paths: &CodeDwellerPaths) -> CommandResult<Vec<SoulView>> {
    // Idempotent: seeds missing defaults and adopts orphan cavemen/*.md files
    // dropped on disk since the last bootstrap. Never touches existing bodies.
    ensure_seeded(paths)?;

    let mut views: Vec<SoulView> = MAIN_SOULS.iter()
        .map(|(id, file, description)| main_soul_view(paths, id, file, description))
        .collect::<CommandResult<Vec<_>>>()?;
    let mut manifests: Vec<SoulManifest> = match fs::read_dir(&paths.souls) {
        Ok(entries) => entries
            .filter_map(Result::ok)
            .map(|entry| entry.path())
            .filter(|path| path.extension().and_then(|e| e.to_str()) == Some("json"))
            .filter_map(|path| {
                let stem = path.file_stem()?.to_str()?.to_string();
                read_manifest(&path, &stem)
            })
            .collect(),
        Err(error) => return Err(registry_err(format!("read souls dir: {error}"))),
    };
    manifests.sort_by(|a, b| a.id.cmp(&b.id));
    views.extend(manifests.iter().map(|m| view_for_manifest(paths, m))
        .collect::<CommandResult<Vec<_>>>()?);
    Ok(views)
}

// Version storage is deliberately separate from the active prompt files.
// All existing model and worker prompt readers continue reading boot/*.md or
// cavemen/*.md; activating a version replaces that one authoritative file.
fn versions_mutex() -> &'static Mutex<()> {
    static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    LOCK.get_or_init(|| Mutex::new(()))
}

fn version_root(paths: &CodeDwellerPaths, id: &str) -> CommandResult<PathBuf> {
    if id.is_empty() || id.len() > 96
        || !id.chars().all(|ch| ch.is_ascii_uppercase() || ch.is_ascii_digit() || ch == '_')
    {
        return Err(registry_err(format!("invalid Soul id: {id:?}")));
    }
    if main_prompt(id).is_none() {
        let _ = load_manifest(paths, id)?;
    }
    Ok(paths.config.join("soul-versions").join(id))
}

fn version_file(paths: &CodeDwellerPaths, id: &str, version: &str) -> PathBuf {
    paths.config.join("soul-versions").join(id).join(format!("{version}.md"))
}

fn read_version_index(paths: &CodeDwellerPaths, id: &str) -> CommandResult<Option<SoulVersionIndex>> {
    let path = version_root(paths, id)?.join("index.json");
    if !path.exists() { return Ok(None); }
    let raw = fs::read_to_string(&path).map_err(|error| registry_err(format!("read Soul versions: {error}")))?;
    let index: SoulVersionIndex = serde_json::from_str(&raw)
        .map_err(|error| registry_err(format!("invalid Soul version index: {error}")))?;
    if index.versions.is_empty()
        || !index.versions.iter().any(|version| version.id == index.active_version)
        || index.versions.iter().any(|version| {
            version.id != "default" &&
                (version.id.len() > 64 || !version.id.starts_with("v-")
                    || !version.id.chars().all(|ch| ch.is_ascii_alphanumeric() || ch == '-'))
        })
    {
        return Err(registry_err(format!("invalid Soul version index for {id}")));
    }
    Ok(Some(index))
}

fn active_version_for(paths: &CodeDwellerPaths, id: &str) -> String {
    read_version_index(paths, id).ok().flatten()
        .map(|index| index.active_version).unwrap_or_else(|| "default".into())
}

fn active_version_name_for(paths: &CodeDwellerPaths, id: &str) -> String {
    read_version_index(paths, id).ok().flatten()
        .and_then(|index| index.versions.into_iter()
            .find(|entry| entry.id == index.active_version).map(|entry| entry.name))
        .unwrap_or_else(|| "Default".into())
}

fn ensure_version_index(paths: &CodeDwellerPaths, id: &str) -> CommandResult<SoulVersionIndex> {
    if let Some(index) = read_version_index(paths, id)? { return Ok(index); }
    let prompt = read_prompt_inner(paths, id)?;
    let root = version_root(paths, id)?;
    fs::create_dir_all(&root).map_err(|error| registry_err(format!("create Soul versions: {error}")))?;
    atomic_write(&root.join("default.md"), prompt.content.as_bytes())?;
    let index = SoulVersionIndex {
        active_version: "default".into(),
        versions: vec![SoulVersion { id: "default".into(), name: "Default".into() }],
    };
    write_version_index(paths, id, &index)?;
    Ok(index)
}

fn write_version_index(paths: &CodeDwellerPaths, id: &str, index: &SoulVersionIndex) -> CommandResult<()> {
    let json = serde_json::to_vec_pretty(index)
        .map_err(|error| registry_err(format!("encode Soul versions: {error}")))?;
    atomic_write(&version_root(paths, id)?.join("index.json"), &json)
}

fn find_version<'a>(index: &'a SoulVersionIndex, version: &str) -> CommandResult<&'a SoulVersion> {
    index.versions.iter().find(|entry| entry.id == version)
        .ok_or_else(|| registry_err(format!("unknown Soul version: {version:?}")))
}

fn list_versions_inner(paths: &CodeDwellerPaths, id: &str) -> CommandResult<SoulVersionsView> {
    let _guard = versions_mutex().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let index = ensure_version_index(paths, id)?;
    Ok(SoulVersionsView {
        soul_id: id.to_string(), active_version: index.active_version, versions: index.versions,
    })
}

#[tauri::command]
pub fn soul_registry_list_versions(
    paths: State<'_, CodeDwellerPaths>, id: String,
) -> CommandResult<SoulVersionsView> {
    list_versions_inner(paths.inner(), &id)
}

fn read_version_inner(paths: &CodeDwellerPaths, id: &str, version: &str) -> CommandResult<SoulPromptView> {
    let _guard = versions_mutex().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let index = ensure_version_index(paths, id)?;
    find_version(&index, version)?;
    // The runtime file is authoritative for the active selection, including
    // changes made outside Cave Workshop. Inactive versions remain snapshots.
    let path = if index.active_version == version {
        match main_prompt(id) {
            Some(file) => paths.boot.join(file),
            None => prompt_path_for(paths, id, &load_manifest(paths, id)?.prompt_file)?,
        }
    } else {
        version_file(paths, id, version)
    };
    let exists = path.exists();
    let content = if exists {
        fs::read_to_string(&path)
            .map_err(|error| registry_err(format!("read Soul version {}: {error}", path.display())))?
    } else {
        String::new()
    };
    Ok(SoulPromptView { id: id.into(), path: path.to_string_lossy().into_owned(), content, exists })
}

#[tauri::command]
pub fn soul_registry_read_version(
    paths: State<'_, CodeDwellerPaths>, id: String, version: String,
) -> CommandResult<SoulPromptView> {
    read_version_inner(paths.inner(), &id, &version)
}

fn save_version_inner(paths: &CodeDwellerPaths, id: &str, version: &str, content: &str) -> CommandResult<SoulPromptView> {
    if content.trim().is_empty() { return Err(registry_err("refusing to save an empty Soul version".into())); }
    let _guard = versions_mutex().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let index = ensure_version_index(paths, id)?;
    find_version(&index, version)?;
    // Once alternatives exist, the starting Default is the user's rollback
    // point. To change it, fork a new named copy instead of overwriting it.
    if version == "default" && index.versions.len() > 1 {
        return Err(registry_err("Default is preserved; use Save as new version to edit it".into()));
    }
    let version_path = version_file(paths, id, version);
    if index.active_version == version {
        let prompt_file = match main_prompt(id) {
            Some(file) => file.to_string(),
            None => load_manifest(paths, id)?.prompt_file,
        };
        let canonical = prompt_path_for(paths, id, &prompt_file)?;
        let existed = canonical.exists();
        let before = if existed {
            fs::read(&canonical).map_err(|error| registry_err(format!("read active Soul before save: {error}")))?
        } else { Vec::new() };
        atomic_write(&canonical, content.as_bytes())?;
        if let Err(error) = atomic_write(&version_path, content.as_bytes()) {
            if existed { let _ = atomic_write(&canonical, &before); }
            else { let _ = fs::remove_file(&canonical); }
            return Err(error);
        }
    } else {
        atomic_write(&version_path, content.as_bytes())?;
    }
    Ok(SoulPromptView {
        id: id.into(), path: version_path.to_string_lossy().into_owned(), content: content.into(), exists: true,
    })
}

#[tauri::command]
pub fn soul_registry_save_version(
    paths: State<'_, CodeDwellerPaths>, id: String, version: String, content: String,
) -> CommandResult<SoulPromptView> {
    save_version_inner(paths.inner(), &id, &version, &content)
}

fn create_version_inner(paths: &CodeDwellerPaths, id: &str, name: &str, content: &str) -> CommandResult<SoulVersionsView> {
    let name = name.trim();
    if name.is_empty() || name.chars().count() > 80 || content.trim().is_empty() {
        return Err(registry_err("Soul version needs a name (up to 80 characters) and nonempty content".into()));
    }
    let _guard = versions_mutex().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut index = ensure_version_index(paths, id)?;
    if index.versions.iter().any(|version| version.name.eq_ignore_ascii_case(name)) {
        return Err(registry_err(format!("Soul version already exists: {name}")));
    }
    let version = format!("v-{}", uuid::Uuid::new_v4().simple());
    let path = version_file(paths, id, &version);
    atomic_write(&path, content.as_bytes())?;
    index.versions.push(SoulVersion { id: version, name: name.into() });
    if let Err(error) = write_version_index(paths, id, &index) {
        let _ = fs::remove_file(path);
        return Err(error);
    }
    Ok(SoulVersionsView { soul_id: id.into(), active_version: index.active_version, versions: index.versions })
}

#[tauri::command]
pub fn soul_registry_create_version(
    paths: State<'_, CodeDwellerPaths>, id: String, name: String, content: String,
) -> CommandResult<SoulVersionsView> {
    create_version_inner(paths.inner(), &id, &name, &content)
}

fn activate_version_inner(paths: &CodeDwellerPaths, id: &str, version: &str) -> CommandResult<SoulVersionsView> {
    let _guard = versions_mutex().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut index = ensure_version_index(paths, id)?;
    find_version(&index, version)?;
    if index.active_version != version {
        let selected = fs::read(&version_file(paths, id, version))
            .map_err(|error| registry_err(format!("read selected Soul version: {error}")))?;
        if selected.iter().all(u8::is_ascii_whitespace) {
            return Err(registry_err("cannot activate an empty Soul".into()));
        }
        let prompt_file = match main_prompt(id) {
            Some(file) => file.to_string(),
            None => load_manifest(paths, id)?.prompt_file,
        };
        let canonical = prompt_path_for(paths, id, &prompt_file)?;
        let existed = canonical.exists();
        let previous = if existed {
            fs::read(&canonical).map_err(|error| registry_err(format!("read active Soul before activation: {error}")))?
        } else { Vec::new() };
        let old_version = version_file(paths, id, &index.active_version);
        // Capture any external edits to the currently active runtime prompt
        // so switching away never discards an on-disk modification.
        if index.active_version != "default" || index.versions.len() == 1 {
            atomic_write(&old_version, &previous)?;
        }
        atomic_write(&canonical, &selected)?;
        index.active_version = version.into();
        if let Err(error) = write_version_index(paths, id, &index) {
            if existed { let _ = atomic_write(&canonical, &previous); }
            else { let _ = fs::remove_file(&canonical); }
            return Err(error);
        }
    }
    Ok(SoulVersionsView { soul_id: id.into(), active_version: index.active_version, versions: index.versions })
}

#[tauri::command]
pub fn soul_registry_activate_version(
    paths: State<'_, CodeDwellerPaths>, id: String, version: String,
) -> CommandResult<SoulVersionsView> {
    activate_version_inner(paths.inner(), &id, &version)
}

#[tauri::command]
pub fn soul_registry_list(paths: State<'_, CodeDwellerPaths>) -> CommandResult<Vec<SoulView>> {
    list_inner(paths.inner())
}

fn set_model_preferences_inner(
    paths: &CodeDwellerPaths,
    id: &str,
    preferences: Vec<SoulModelPreference>,
) -> CommandResult<SoulView> {
    validate_model_soul_id(id)?;
    ensure_seeded(paths)?;
    let mut view = if let Some((_, file, description)) = MAIN_SOULS.iter().find(|(main, _, _)| *main == id) {
        main_soul_view(paths, id, file, description)?
    } else {
        view_for_manifest(paths, &load_manifest(paths, id)?)?
    };
    validate_model_preferences(paths, &preferences)?;
    let _guard = model_preferences_mutex().lock()
        .map_err(|error| registry_err(format!("lock Soul model preferences: {error}")))?;
    let mut saved = read_model_preferences(paths)?;
    if preferences.is_empty() {
        saved.remove(id);
    } else {
        saved.insert(id.to_string(), preferences.clone());
    }
    let bytes = serde_json::to_vec_pretty(&saved)
        .map_err(|error| registry_err(format!("serialize Soul model preferences: {error}")))?;
    atomic_write(&model_preferences_path(paths), &bytes)?;
    view.model_preference = preferences.first().cloned();
    view.model_preferences = preferences;
    Ok(view)
}

#[tauri::command]
pub fn soul_registry_set_model_preferences(
    paths: State<'_, CodeDwellerPaths>,
    id: String,
    preferences: Vec<SoulModelPreference>,
) -> CommandResult<SoulView> {
    set_model_preferences_inner(paths.inner(), &id, preferences)
}

/// Compatibility for the earlier single-model picker until all clients move
/// to ranked lists.
fn set_model_preference_inner(
    paths: &CodeDwellerPaths,
    id: &str,
    preference: Option<SoulModelPreference>,
) -> CommandResult<SoulView> {
    set_model_preferences_inner(paths, id, preference.into_iter().collect())
}

#[tauri::command]
pub fn soul_registry_set_model_preference(
    paths: State<'_, CodeDwellerPaths>,
    id: String,
    preference: Option<SoulModelPreference>,
) -> CommandResult<SoulView> {
    set_model_preference_inner(paths.inner(), &id, preference)
}

fn read_prompt_inner(paths: &CodeDwellerPaths, id: &str) -> CommandResult<SoulPromptView> {
    let prompt_file = if let Some(main) = main_prompt(id) {
        main.to_string()
    } else {
        load_manifest(paths, id)?.prompt_file
    };
    let path = prompt_path_for(paths, id, &prompt_file)?;
    let exists = path.exists();
    let content = if exists {
        fs::read_to_string(&path)
            .map_err(|error| registry_err(format!("read {}: {error}", path.display())))?
    } else {
        String::new()
    };
    Ok(SoulPromptView {
        id: id.to_string(),
        path: path.to_string_lossy().to_string(),
        content,
        exists,
    })
}

#[tauri::command]
pub fn soul_registry_read_prompt(
    paths: State<'_, CodeDwellerPaths>,
    id: String,
) -> CommandResult<SoulPromptView> {
    read_prompt_inner(paths.inner(), &id)
}

fn save_prompt_inner(
    paths: &CodeDwellerPaths,
    id: &str,
    content: &str,
) -> CommandResult<SoulPromptView> {
    if content.trim().is_empty() {
        return Err(registry_err(format!(
            "refusing to save an empty prompt for {id}"
        )));
    }
    let prompt_file = if let Some(main) = main_prompt(id) {
        main.to_string()
    } else {
        load_manifest(paths, id)?.prompt_file
    };
    let path = prompt_path_for(paths, id, &prompt_file)?;
    let _guard = versions_mutex().lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    atomic_write(&path, content.as_bytes())?;
    let index = read_version_index(paths, id)?;
    if let Some(index) = index {
        if index.active_version != "default" || index.versions.len() == 1 {
            atomic_write(&version_file(paths, id, &index.active_version), content.as_bytes())?;
        }
    }
    Ok(SoulPromptView {
        id: id.to_string(),
        path: path.to_string_lossy().to_string(),
        content: content.to_string(),
        exists: true,
    })
}

#[tauri::command]
pub fn soul_registry_save_prompt(
    paths: State<'_, CodeDwellerPaths>,
    id: String,
    content: String,
) -> CommandResult<SoulPromptView> {
    save_prompt_inner(paths.inner(), &id, &content)
}

fn save_manifest_inner(
    paths: &CodeDwellerPaths,
    id: &str,
    patch: SoulManifestPatch,
) -> CommandResult<SoulView> {
    if main_prompt(id).is_some() {
        if patch.tools.is_none() || patch.description.is_some() || patch.tags.is_some() || patch.memory_access.is_some()
            || patch.enabled.is_some()
        {
            return Err(registry_err("main-agent Soul metadata is fixed; only tool selection is editable".into()));
        }
        if let Some(tools) = patch.tools {
            save_main_tools(paths, id, tools)?;
        }
        let (_, file, description) = MAIN_SOULS.iter().find(|(main, _, _)| *main == id)
            .expect("validated main Soul id");
        return main_soul_view(paths, id, file, description);
    }
    let mut manifest = load_manifest(paths, id)?;

    if let Some(tools) = patch.tools {
        let permitted = permitted_tools_for(&manifest);
        let illegal: Vec<&String> = tools.iter().filter(|t| !permitted.contains(t)).collect();
        if !illegal.is_empty() {
            return Err(registry_err(format!(
                "tools not permitted for {id}: {illegal:?}"
            )));
        }
        manifest.tools = tools;
        // Reconciliation backfills tools absent from seen_tools. Record every
        // offered tool at the point of this user's edit, including those
        // explicitly switched OFF, so a subsequent seeding pass can't undo it.
        manifest.seen_tools = permitted;
    }
    if let Some(description) = patch.description {
        manifest.description = description;
    }
    if let Some(tags) = patch.tags {
        manifest.tags = tags;
    }
    if let Some(memory_access) = patch.memory_access {
        manifest.memory_access = memory_access;
    }
    if let Some(enabled) = patch.enabled {
        if !enabled && STRUCTURAL_SOULS.contains(&id) {
            return Err(registry_err(format!(
                "{id} is structural and cannot be disabled"
            )));
        }
        manifest.enabled = enabled;
    }

    write_manifest(&manifest_path(&paths.souls, id), &manifest)?;
    view_for_manifest(paths, &manifest)
}

#[tauri::command]
pub fn soul_registry_save_manifest(
    paths: State<'_, CodeDwellerPaths>,
    id: String,
    patch: SoulManifestPatch,
) -> CommandResult<SoulView> {
    save_manifest_inner(paths.inner(), &id, patch)
}

#[tauri::command]
pub fn soul_registry_set_enabled(
    paths: State<'_, CodeDwellerPaths>,
    id: String,
    enabled: bool,
) -> CommandResult<SoulView> {
    save_manifest_inner(
        paths.inner(),
        &id,
        SoulManifestPatch {
            description: None,
            tags: None,
            tools: None,
            memory_access: None,
            enabled: Some(enabled),
        },
    )
}

fn sanitize_new_soul_id(name: &str) -> CommandResult<String> {
    let id: String = name
        .trim()
        .to_ascii_uppercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let id = id.trim_matches('_').to_string();
    if id.is_empty() {
        return Err(registry_err(format!("invalid soul name: {name:?}")));
    }
    if main_prompt(&id).is_some() {
        return Err(registry_err(format!("{id} is a reserved main-agent Soul")));
    }
    Ok(id)
}

fn create_inner(paths: &CodeDwellerPaths, input: SoulCreateInput) -> CommandResult<SoulView> {
    let id = sanitize_new_soul_id(&input.name)?;
    let manifest_file = manifest_path(&paths.souls, &id);
    if manifest_file.exists() {
        return Err(registry_err(format!("soul already exists: {id}")));
    }

    let prompt_file = format!("{id}.md");
    let prompt_path = paths.cavemen.join(&prompt_file);
    // Never overwrite: adopting an existing hand-written markdown is the
    // expected path for users who drop files into cavemen/ themselves.
    if !prompt_path.exists() {
        let description = input.description.clone().unwrap_or_default();
        let body = format!(
            "# {id}.md — {display}\n\n## Identity & Role\n{description}\n\n## Voice\nInherits from CAVEMAN.md.\n\n## Method\n- Execute the task exactly as described.\n- Surface blockers instead of guessing.\n",
            id = id,
            display = input.name.trim(),
            description = if description.is_empty() {
                "Describe what this soul is for."
            } else {
                &description
            },
        );
        atomic_write(&prompt_path, body.as_bytes())?;
    }

    let manifest = SoulManifest {
        id: id.clone(),
        display_name: input.name.trim().to_string(),
        prompt_file,
        description: input.description.unwrap_or_default(),
        tags: Vec::new(),
        tools: Vec::new(),
        seen_tools: Vec::new(),
        memory_access: false,
        enabled: true,
    };
    write_manifest(&manifest_file, &manifest)?;
    view_for_manifest(paths, &manifest)
}

#[tauri::command]
pub fn soul_registry_create(
    paths: State<'_, CodeDwellerPaths>,
    input: SoulCreateInput,
) -> CommandResult<SoulView> {
    create_inner(paths.inner(), input)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn preference(kind: &str, provider: &str, model: &str, context_max: u32, reasoning: Option<&str>) -> SoulModelPreference {
        SoulModelPreference {
            model_binding: PersistedModelBinding {
                kind: kind.into(),
                provider_id: provider.into(),
                model_id: model.into(),
                context_max,
            },
            reasoning_effort: reasoning.map(str::to_string),
        }
    }

    fn temp_paths(label: &str) -> CodeDwellerPaths {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let root = std::env::temp_dir().join(format!("cd-soul-registry-{label}-{unique}"));
        let paths = CodeDwellerPaths::from_roots(
            root.join("appdata"),
            "test".to_string(),
            root.join("project"),
        );
        paths.ensure_directories().unwrap();
        paths
    }

    #[test]
    fn model_preference_roundtrips_for_main_and_worker_souls_and_clears_individually() {
        let paths = temp_paths("model-preferences");
        let initial = list_inner(&paths).unwrap();
        assert!(initial.iter().all(|view| view.model_preference.is_none()));

        let choices = [
            ("CAVEMAN", preference("frontier", "openai", "gpt-6", 131072, Some("high"))),
            ("AGENTIC_CAVEMAN", preference("subscription", "codex", "gpt-6", 65536, None)),
            ("CODE_DWELLER", preference("api_key", "anthropic", "claude", 32768, Some("medium"))),
            ("CODING", preference("frontier", "openai", "gpt-5", 32768, Some("low"))),
            ("RESEARCH", preference("frontier", "google", "gemini", 32768, None)),
        ];
        for (id, selected) in &choices {
            let updated = set_model_preference_inner(&paths, id, Some(selected.clone())).unwrap();
            assert_eq!(updated.model_preference.as_ref(), Some(selected));
            assert_eq!(soul_model_preferences(&paths, id).unwrap().first(), Some(selected));
        }
        let disk: serde_json::Value = serde_json::from_slice(
            &fs::read(model_preferences_path(&paths)).unwrap(),
        ).unwrap();
        assert_eq!(disk["CAVEMAN"][0]["modelBinding"]["modelId"], "gpt-6");
        assert_eq!(disk["CAVEMAN"][0]["reasoningEffort"], "high");
        assert!(disk["CAVEMAN"][0].get("model_binding").is_none());
        let after_restart = list_inner(&paths).unwrap();
        for (id, selected) in &choices {
            assert_eq!(after_restart.iter().find(|view| view.id == *id).unwrap().model_preference.as_ref(), Some(selected));
        }

        let cleared = set_model_preference_inner(&paths, "CAVEMAN", None).unwrap();
        assert!(cleared.model_preference.is_none());
        assert!(soul_model_preferences(&paths, "CAVEMAN").unwrap().is_empty());
        assert_eq!(soul_model_preferences(&paths, "CODING").unwrap(), vec![choices[3].1.clone()]);
        assert!(list_inner(&paths).unwrap().iter().find(|view| view.id == "CAVEMAN")
            .unwrap().model_preference.is_none());
        fs::remove_dir_all(&paths.data_root).unwrap();
    }

    #[test]
    fn model_preference_rejects_invalid_soul_model_and_reasoning_without_writing() {
        let paths = temp_paths("invalid-model-preference");
        list_inner(&paths).unwrap();
        let valid = preference("frontier", "openai", "gpt-6", 32768, Some("medium"));
        set_model_preference_inner(&paths, "CODING", Some(valid.clone())).unwrap();
        let before = fs::read(model_preferences_path(&paths)).unwrap();

        for invalid in [
            preference("not-a-kind", "openai", "gpt-6", 32768, None),
            preference("frontier", " ", "gpt-6", 32768, None),
            preference("frontier", "openai", " ", 32768, None),
            preference("frontier", "openai", "gpt-6", 32768, Some(" ")),
            preference("frontier", "openai", "gpt-6", 32768, Some(&"x".repeat(65))),
        ] {
            assert!(set_model_preference_inner(&paths, "CODING", Some(invalid)).is_err());
        }
        assert!(set_model_preference_inner(&paths, "UNKNOWN", Some(valid.clone())).is_err());
        assert!(set_model_preference_inner(&paths, "../CODING", None).is_err());
        assert!(soul_model_preferences(&paths, "UNKNOWN").unwrap().is_empty());
        assert_eq!(fs::read(model_preferences_path(&paths)).unwrap(), before);
        fs::remove_dir_all(&paths.data_root).unwrap();
    }

    #[test]
    fn local_model_preference_requires_successful_load_and_verified_context() {
        let paths = temp_paths("local-model-preference");
        list_inner(&paths).unwrap();
        fs::create_dir_all(paths.models.join("local")).unwrap();
        fs::write(paths.models.join("local/test.gguf"), b"test GGUF").unwrap();
        let selected = preference("local", "", "local/test.gguf", 65536, Some("high"));
        assert!(set_model_preference_inner(&paths, "CODING", Some(selected.clone())).is_err());

        let launch_profile = crate::sidecar::ModelProfile {
            ctx_size: Some(65536),
            n_gpu_layers: Some(0),
            parallel: Some(1),
            ..Default::default()
        };
        fs::write(paths.config.join("model-profiles.json"), serde_json::to_vec(&serde_json::json!({
            "local/test.gguf": launch_profile,
        })).unwrap()).unwrap();
        // A profile by itself is not proof of a successful inference load.
        let unready = crate::model_profiles::local_model_prepick_status(&paths, "local/test.gguf").unwrap();
        assert_eq!(unready.reason.as_deref(), Some("never_loaded"));
        assert!(set_model_preference_inner(&paths, "CODING", Some(selected.clone())).is_err());
        assert!(!model_preferences_path(&paths).exists());

        crate::model_profiles::record_healthy_inference_load(&paths, "local/test.gguf", &launch_profile, 65536, None).unwrap();
        let mut wrong_context = selected.clone();
        wrong_context.model_binding.context_max = 4096;
        assert!(set_model_preference_inner(&paths, "CODING", Some(wrong_context)).is_err());
        let updated = set_model_preference_inner(&paths, "CODING", Some(selected.clone())).unwrap();
        assert_eq!(updated.model_preference, Some(selected.clone()));
        assert_eq!(soul_model_preferences(&paths, "CODING").unwrap(), vec![selected.clone()]);
        // Changing a previously validated local profile invalidates the
        // pre-pick for future sessions, even though its saved Soul choice is
        // retained and can be fixed in Model Control Center.
        let changed_profile = crate::sidecar::ModelProfile {
            ctx_size: Some(131072), ..launch_profile.clone()
        };
        fs::write(paths.config.join("model-profiles.json"), serde_json::to_vec(&serde_json::json!({
            "local/test.gguf": changed_profile,
        })).unwrap()).unwrap();
        assert!(soul_model_preferences(&paths, "CODING").is_err());
        let still_saved = read_model_preferences(&paths).unwrap();
        assert_eq!(still_saved.get("CODING"), Some(&vec![selected]));
        fs::remove_dir_all(&paths.data_root).unwrap();
    }

    #[test]
    fn ranked_soul_models_round_trip_reorder_and_remove_without_changing_other_souls() {
        let paths = temp_paths("ranked-models");
        list_inner(&paths).unwrap();
        let first = preference("frontier", "openai", "gpt-6", 131072, Some("high"));
        let second = preference("subscription", "codex", "gpt-6", 65536, None);
        let third = preference("api_key", "anthropic", "claude", 32768, Some("medium"));
        set_model_preferences_inner(&paths, "CAVEMAN", vec![first.clone(), second.clone(), third.clone()]).unwrap();
        set_model_preferences_inner(&paths, "CODING", vec![third.clone()]).unwrap();

        let order = vec![third.clone(), first.clone(), second.clone()];
        let updated = set_model_preferences_inner(&paths, "CAVEMAN", order.clone()).unwrap();
        assert_eq!(updated.model_preferences, order);
        assert_eq!(updated.model_preference, Some(third.clone()));
        assert_eq!(soul_model_preferences(&paths, "CAVEMAN").unwrap(), order);
        let disk: serde_json::Value = serde_json::from_slice(&fs::read(model_preferences_path(&paths)).unwrap()).unwrap();
        assert!(disk["CAVEMAN"].is_array());
        assert_eq!(disk["CAVEMAN"][0]["modelBinding"]["modelId"], "claude");
        assert_eq!(disk["CAVEMAN"][1]["reasoningEffort"], "high");
        assert_eq!(disk["CAVEMAN"][2]["modelBinding"]["providerId"], "codex");
        let cold = list_inner(&paths).unwrap();
        assert_eq!(cold.iter().find(|soul| soul.id == "CAVEMAN").unwrap().model_preferences, order);
        assert_eq!(cold.iter().find(|soul| soul.id == "CODING").unwrap().model_preferences, vec![third.clone()]);

        set_model_preferences_inner(&paths, "CAVEMAN", vec![second.clone()]).unwrap();
        assert_eq!(soul_model_preferences(&paths, "CAVEMAN").unwrap(), vec![second]);
        let cleared = set_model_preferences_inner(&paths, "CAVEMAN", vec![]).unwrap();
        assert!(cleared.model_preferences.is_empty());
        assert!(cleared.model_preference.is_none());
        assert!(soul_model_preferences(&paths, "CAVEMAN").unwrap().is_empty());
        assert_eq!(soul_model_preferences(&paths, "CODING").unwrap(), vec![third]);
        fs::remove_dir_all(&paths.data_root).unwrap();
    }

    #[test]
    fn old_single_model_settings_load_as_rank_one_and_migrate_on_save() {
        let paths = temp_paths("legacy-model");
        list_inner(&paths).unwrap();
        let legacy = preference("frontier", "openai", "gpt-6", 131072, Some("high"));
        fs::write(model_preferences_path(&paths), serde_json::to_vec_pretty(&serde_json::json!({
            "CAVEMAN": legacy,
            "CODING": preference("api_key", "anthropic", "claude", 32768, None),
        })).unwrap()).unwrap();
        assert_eq!(soul_model_preferences(&paths, "CAVEMAN").unwrap(), vec![legacy.clone()]);
        assert_eq!(list_inner(&paths).unwrap().iter().find(|view| view.id == "CAVEMAN").unwrap().model_preferences, vec![legacy.clone()]);

        let fallback = preference("subscription", "codex", "gpt-6", 65536, Some("low"));
        set_model_preferences_inner(&paths, "CAVEMAN", vec![legacy.clone(), fallback.clone()]).unwrap();
        let disk: serde_json::Value = serde_json::from_slice(&fs::read(model_preferences_path(&paths)).unwrap()).unwrap();
        assert!(disk["CAVEMAN"].is_array());
        assert_eq!(disk["CAVEMAN"].as_array().unwrap().len(), 2);
        assert!(disk["CODING"].is_array(), "preserve and migrate untouched legacy Soul preferences");
        assert_eq!(soul_model_preferences(&paths, "CAVEMAN").unwrap(), vec![legacy, fallback]);
        fs::remove_dir_all(&paths.data_root).unwrap();
    }

    #[test]
    fn ranked_models_reject_duplicate_identity_invalid_entries_and_oversized_lists() {
        let paths = temp_paths("ranked-invalid");
        list_inner(&paths).unwrap();
        let first = preference("frontier", "openai", "gpt-6", 131072, Some("high"));
        set_model_preferences_inner(&paths, "CODING", vec![first.clone()]).unwrap();
        let before = fs::read(model_preferences_path(&paths)).unwrap();

        let mut duplicate = first.clone();
        duplicate.reasoning_effort = Some("low".into());
        duplicate.model_binding.context_max = 65536;
        assert!(set_model_preferences_inner(&paths, "CODING", vec![first.clone(), duplicate]).is_err());
        assert!(set_model_preferences_inner(&paths, "CODING", vec![
            first.clone(), preference("frontier", "", "gpt-5", 32768, None),
        ]).is_err());
        let excessive = (0..=MAX_SOUL_MODEL_PREFERENCES)
            .map(|index| preference("frontier", "openai", &format!("model-{index}"), 32768, None))
            .collect::<Vec<_>>();
        assert!(set_model_preferences_inner(&paths, "CODING", excessive).is_err());
        assert!(set_model_preferences_inner(&paths, "UNKNOWN", vec![first]).is_err());
        assert_eq!(fs::read(model_preferences_path(&paths)).unwrap(), before);
        fs::remove_dir_all(&paths.data_root).unwrap();
    }

    #[test]
    fn stale_local_fallback_blocks_new_session_but_remains_visible_for_removal() {
        let paths = temp_paths("stale-ranked-local");
        list_inner(&paths).unwrap();
        fs::create_dir_all(paths.models.join("local")).unwrap();
        fs::write(paths.models.join("local/test.gguf"), b"test GGUF").unwrap();
        let launch = crate::sidecar::ModelProfile {
            ctx_size: Some(65536),
            n_gpu_layers: Some(0),
            parallel: Some(1),
            ..Default::default()
        };
        fs::write(paths.config.join("model-profiles.json"), serde_json::to_vec(&serde_json::json!({
            "local/test.gguf": launch,
        })).unwrap()).unwrap();
        crate::model_profiles::record_healthy_inference_load(&paths, "local/test.gguf", &launch, 65536, None).unwrap();

        let main = preference("frontier", "openai", "gpt-6", 131072, Some("high"));
        let fallback = preference("local", "", "local/test.gguf", 65536, None);
        let choices = vec![main.clone(), fallback];
        set_model_preferences_inner(&paths, "CAVEMAN", choices.clone()).unwrap();
        assert_eq!(soul_model_preferences(&paths, "CAVEMAN").unwrap(), choices);

        let changed = crate::sidecar::ModelProfile {
            ctx_size: Some(131072), ..launch
        };
        fs::write(paths.config.join("model-profiles.json"), serde_json::to_vec(&serde_json::json!({
            "local/test.gguf": changed,
        })).unwrap()).unwrap();
        assert!(soul_model_preferences(&paths, "CAVEMAN").is_err(),
            "stale local fallback must block session seed even when primary is frontier");
        assert_eq!(list_inner(&paths).unwrap().iter().find(|view| view.id == "CAVEMAN").unwrap().model_preferences, choices,
            "stale saved choice must remain visible in the Soul card for removal");
        set_model_preferences_inner(&paths, "CAVEMAN", vec![main.clone()]).unwrap();
        assert_eq!(soul_model_preferences(&paths, "CAVEMAN").unwrap(), vec![main]);
        fs::remove_dir_all(&paths.data_root).unwrap();
    }

    #[test]
    fn list_seeds_defaults_and_puts_caveman_first() {
        let paths = temp_paths("list");
        let views = list_inner(&paths).unwrap();
        assert_eq!(views[0].id, CAVEMAN_ID);
        assert!(views[0].canonical);
        assert_eq!(
            views.iter().take(3).map(|soul| soul.id.as_str()).collect::<Vec<_>>(),
            ["CAVEMAN", "AGENTIC_CAVEMAN", "CODE_DWELLER"]
        );
        assert!(views.iter().take(3).all(|soul| soul.canonical && soul.active_version == "default"));
        let ids: Vec<&str> = views.iter().map(|v| v.id.as_str()).collect();
        for expected in ["GENERALIST", "RESEARCH", "CODING", "WRITER"] {
            assert!(ids.contains(&expected), "missing {expected} in {ids:?}");
        }
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn list_adopts_orphan_markdown() {
        let paths = temp_paths("orphan");
        fs::write(paths.cavemen.join("SCRIBE.md"), "# SCRIBE").unwrap();
        let views = list_inner(&paths).unwrap();
        let scribe = views.iter().find(|v| v.id == "SCRIBE").unwrap();
        assert!(scribe.prompt_exists);
        assert!(scribe.enabled);
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn strict_manifest_snapshot_fails_closed_with_typed_missing_and_unreadable_errors() {
        let missing_paths = temp_paths("strict-missing");
        list_inner(&missing_paths).unwrap();
        let missing_path = manifest_path(&missing_paths.souls, "CODING");
        fs::remove_file(&missing_path).unwrap();
        assert!(matches!(
            strict_manifest_snapshot(&missing_paths, "CODING"),
            Err(StrictManifestSnapshotError::Missing { soul_id, path })
                if soul_id == "CODING" && path == missing_path
        ));
        let _ = fs::remove_dir_all(&missing_paths.data_root);

        let unreadable_paths = temp_paths("strict-unreadable");
        list_inner(&unreadable_paths).unwrap();
        let unreadable_path = manifest_path(&unreadable_paths.souls, "CODING");
        fs::write(&unreadable_path, b"{ definitely not valid json").unwrap();
        assert!(matches!(
            strict_manifest_snapshot(&unreadable_paths, "CODING"),
            Err(StrictManifestSnapshotError::Unreadable { soul_id, path })
                if soul_id == "CODING" && path == unreadable_path
        ));
        let _ = fs::remove_dir_all(&unreadable_paths.data_root);
    }

    #[test]
    fn strict_manifest_snapshot_fingerprint_is_stable_for_equivalent_tool_order() {
        let paths = temp_paths("strict-fingerprint");
        list_inner(&paths).unwrap();

        let first = strict_manifest_snapshot(&paths, "CODING").unwrap();
        let path = manifest_path(&paths.souls, "CODING");
        let mut manifest = read_manifest(&path, "CODING").unwrap();
        manifest.tools.reverse();
        manifest.seen_tools.reverse();
        write_manifest(&path, &manifest).unwrap();

        let reordered = strict_manifest_snapshot(&paths, "CODING").unwrap();
        assert_eq!(first.tools, reordered.tools);
        assert_eq!(first.fingerprint, reordered.fingerprint);

        manifest.tools.retain(|tool| tool != "edit_file");
        write_manifest(&path, &manifest).unwrap();
        let reduced = strict_manifest_snapshot(&paths, "CODING").unwrap();
        assert!(!reduced.tools.contains(&"edit_file".to_string()));
        assert_ne!(first.fingerprint, reduced.fingerprint);

        let _ = fs::remove_dir_all(&paths.data_root);
    }

    /// Every default soul starts with everything its capability entry permits;
    /// the seeded 14-of-23 shortfall must not come back.
    #[test]
    fn every_seeded_soul_starts_with_its_whole_permitted_set() {
        let paths = temp_paths("seeded");
        let views = list_inner(&paths).unwrap();
        for view in views.iter().filter(|view| !view.canonical) {
            let permitted = all_permitted_tools(&view.id);
            if permitted.is_empty() {
                continue;
            }
            assert_eq!(
                view.tools.len(),
                permitted.len(),
                "{} seeded with {} of {} permitted tools",
                view.id,
                view.tools.len(),
                permitted.len()
            );
        }
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn manifest_tools_cannot_exceed_matrix_permitted_set() {
        let paths = temp_paths("tools");
        list_inner(&paths).unwrap();
        let error = save_manifest_inner(
            &paths,
            "RESEARCH",
            SoulManifestPatch {
                description: None,
                tags: None,
                tools: Some(vec!["run_command".to_string()]),
                memory_access: None,
                enabled: None,
            },
        );
        assert!(error.is_err(), "RESEARCH must not gain run_command");

        let ok = save_manifest_inner(
            &paths,
            "RESEARCH",
            SoulManifestPatch {
                description: None,
                tags: None,
                tools: Some(vec!["read_file".to_string()]),
                memory_access: None,
                enabled: None,
            },
        );
        assert!(ok.is_ok());
        // A removed worker tool must not silently come back after startup
        // reconciliation, even when this is the first recorded user edit.
        let updated = read_manifest(&manifest_path(&paths.souls, "RESEARCH"), "RESEARCH").unwrap();
        assert_eq!(updated.tools, ["read_file"]);
        assert_eq!(updated.seen_tools, permitted_tools_for(&updated));
        ensure_seeded(&paths).unwrap();
        let after_restart = read_manifest(&manifest_path(&paths.souls, "RESEARCH"), "RESEARCH").unwrap();
        assert_eq!(after_restart.tools, ["read_file"]);
        assert_eq!(strict_manifest_snapshot(&paths, "RESEARCH").unwrap().tools, ["read_file"]);
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn main_soul_tool_selection_is_per_identity_and_matches_runtime_registry() {
        let paths = temp_paths("main-tools");
        let initial = list_inner(&paths).unwrap();
        let available = main_permitted_tools();
        assert!(available.contains(&"run_command".to_string()));
        assert!(available.contains(&"cave_tools_search".to_string()));
        for id in ["CAVEMAN", "AGENTIC_CAVEMAN", "CODE_DWELLER"] {
            let view = initial.iter().find(|view| view.id == id).unwrap();
            assert_eq!(view.tools, available);
            assert_eq!(view.permitted_tools, available);
        }
        let selected: Vec<String> = available.iter()
            .filter(|name| !["run_command", "browser_navigate", "cave_tools_search"].contains(&name.as_str()))
            .cloned().collect();
        let modified = save_manifest_inner(&paths, "CODE_DWELLER", SoulManifestPatch {
            description: None, tags: None, tools: Some(selected.clone()), memory_access: None, enabled: None,
        }).unwrap();
        assert_eq!(modified.tools, selected);
        assert!(!main_tool_is_enabled(&paths, "CODE_DWELLER", "run_command").unwrap());
        assert!(!main_tool_is_enabled(&paths, "CODE_DWELLER", "browser_navigate").unwrap());
        assert!(main_tool_is_enabled(&paths, "CAVEMAN", "run_command").unwrap());
        let mut exposed = vec!["run_command".into(), "read_file".into(), "browser_navigate".into()];
        main_tools_filter(&paths, "CODE_DWELLER", &mut exposed).unwrap();
        assert_eq!(exposed, ["read_file"]);
        assert_eq!(list_inner(&paths).unwrap().iter().find(|view| view.id == "CODE_DWELLER").unwrap().tools, selected);
        let invalid = save_manifest_inner(&paths, "CAVEMAN", SoulManifestPatch {
            description: None, tags: None, tools: Some(vec!["invented_tool".into()]), memory_access: None, enabled: None,
        });
        assert!(invalid.is_err());
        assert_eq!(main_id_for_mode(Some("agentic")), "AGENTIC_CAVEMAN");
        assert_eq!(main_id_for_mode(Some("code")), "CODE_DWELLER");
        assert_eq!(main_id_for_mode(Some("caveman")), "CAVEMAN");
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn corrupt_main_tool_configuration_never_grants_every_tool_by_default() {
        let paths = temp_paths("main-tools-corrupt");
        list_inner(&paths).unwrap();
        let path = main_tool_config_path(&paths, "CAVEMAN").unwrap();
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, "{invalid JSON").unwrap();
        assert!(main_tool_is_enabled(&paths, "CAVEMAN", "run_command").is_err());
        assert!(list_inner(&paths).is_err());
        let _ = fs::remove_dir_all(&paths.data_root);
    }


    #[test]
    fn create_never_overwrites_existing_markdown() {
        let paths = temp_paths("create");
        list_inner(&paths).unwrap();
        fs::write(paths.cavemen.join("POET.md"), "# handwritten").unwrap();
        create_inner(
            &paths,
            SoulCreateInput {
                name: "poet".to_string(),
                description: None,
            },
        )
        .unwrap();
        assert_eq!(
            fs::read_to_string(paths.cavemen.join("POET.md")).unwrap(),
            "# handwritten"
        );
        assert!(create_inner(
            &paths,
            SoulCreateInput {
                name: "poet".to_string(),
                description: None,
            },
        )
        .is_err());
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn prompt_roundtrip_and_empty_save_rejected() {
        let paths = temp_paths("prompt");
        list_inner(&paths).unwrap();
        save_prompt_inner(&paths, "CODING", "# CODING v2").unwrap();
        assert_eq!(
            read_prompt_inner(&paths, "CODING").unwrap().content,
            "# CODING v2"
        );
        assert!(save_prompt_inner(&paths, "CODING", "   ").is_err());
        // CAVEMAN resolves into boot/, not cavemen/.
        fs::write(paths.boot.join("CAVEMAN.md"), "# canon").unwrap();
        let caveman = read_prompt_inner(&paths, CAVEMAN_ID).unwrap();
        assert!(caveman.path.replace('\\', "/").ends_with("boot/CAVEMAN.md"));
        for (id, file) in [("AGENTIC_CAVEMAN", "AGENTIC_CAVEMAN.md"), ("CODE_DWELLER", "CODE_DWELLER.md")] {
            fs::write(paths.boot.join(file), format!("# {id}")).unwrap();
            assert!(read_prompt_inner(&paths, id).unwrap().path.replace('\\', "/").ends_with(&format!("boot/{file}")));
            assert!(save_manifest_inner(&paths, id, SoulManifestPatch {
                description: None, tags: None, tools: None, memory_access: None, enabled: None,
            }).is_err());
        }
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn named_versions_do_not_change_runtime_until_activated_and_restore_default() {
        let paths = temp_paths("versions");
        list_inner(&paths).unwrap();
        for (id, file) in [
            ("CAVEMAN", paths.boot.join("CAVEMAN.md")),
            ("AGENTIC_CAVEMAN", paths.boot.join("AGENTIC_CAVEMAN.md")),
            ("CODE_DWELLER", paths.boot.join("CODE_DWELLER.md")),
            ("CODING", paths.cavemen.join("CODING.md")),
        ] {
            fs::write(&file, format!("# Original {id}")).unwrap();
            let initial = list_versions_inner(&paths, id).unwrap();
            assert_eq!(initial.active_version, "default");
            assert_eq!(initial.versions.len(), 1);
            let created = create_version_inner(&paths, id, "Experimental", &format!("# Experimental {id}")).unwrap();
            let alternative = created.versions.last().unwrap().id.clone();
            assert_eq!(fs::read_to_string(&file).unwrap(), format!("# Original {id}"));
            assert_eq!(read_version_inner(&paths, id, &alternative).unwrap().content, format!("# Experimental {id}"));
            assert_eq!(created.active_version, "default");
            assert!(save_version_inner(&paths, id, "default", "# would overwrite original").is_err());
            activate_version_inner(&paths, id, &alternative).unwrap();
            assert_eq!(fs::read_to_string(&file).unwrap(), format!("# Experimental {id}"));
            save_version_inner(&paths, id, &alternative, &format!("# Revised {id}")).unwrap();
            assert_eq!(fs::read_to_string(&file).unwrap(), format!("# Revised {id}"));
            // The unchanged default is independent of edits to the active copy.
            assert_eq!(read_version_inner(&paths, id, "default").unwrap().content, format!("# Original {id}"));
            activate_version_inner(&paths, id, "default").unwrap();
            assert_eq!(fs::read_to_string(&file).unwrap(), format!("# Original {id}"));
            assert_eq!(read_version_inner(&paths, id, &alternative).unwrap().content, format!("# Revised {id}"));
            assert_eq!(list_versions_inner(&paths, id).unwrap().active_version, "default");
            assert_eq!(list_inner(&paths).unwrap().iter().find(|soul| soul.id == id).unwrap().active_version, "default");
        }
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn inactive_edits_and_invalid_version_requests_cannot_change_live_prompt() {
        let paths = temp_paths("version-guards");
        list_inner(&paths).unwrap();
        let file = paths.cavemen.join("CODING.md");
        fs::write(&file, "# baseline").unwrap();
        let created = create_version_inner(&paths, "CODING", "Different", "# alternative").unwrap();
        let variant = &created.versions[1].id;
        save_version_inner(&paths, "CODING", variant, "# changed, inactive").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "# baseline");
        assert!(create_version_inner(&paths, "CODING", "different", "# duplicate").is_err());
        assert!(save_version_inner(&paths, "CODING", variant, "  ").is_err());
        assert!(read_version_inner(&paths, "CODING", "../default").is_err());
        assert!(activate_version_inner(&paths, "CODING", "../default").is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "# baseline");
        // A legacy/direct edit can change the live file, but never replaces
        // the preserved Default once alternate versions exist.
        save_prompt_inner(&paths, "CODING", "# legacy edit").unwrap();
        assert_eq!(fs::read_to_string(version_file(&paths, "CODING", "default")).unwrap(), "# baseline");
        activate_version_inner(&paths, "CODING", variant).unwrap();
        activate_version_inner(&paths, "CODING", "default").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "# baseline");
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn missing_worker_prompt_is_editable_and_can_be_versioned() {
        let paths = temp_paths("missing-worker-prompt");
        list_inner(&paths).unwrap();
        let file = paths.cavemen.join("CODING.md");
        if file.exists() { fs::remove_file(&file).unwrap(); }
        assert!(!read_version_inner(&paths, "CODING", "default").unwrap().exists);
        save_version_inner(&paths, "CODING", "default", "# recreated prompt").unwrap();
        assert_eq!(fs::read_to_string(&file).unwrap(), "# recreated prompt");
        assert_eq!(read_version_inner(&paths, "CODING", "default").unwrap().content, "# recreated prompt");
        let _ = fs::remove_dir_all(&paths.data_root);
    }

    #[test]
    fn traversal_prompt_file_is_rejected() {
        let paths = temp_paths("traversal");
        list_inner(&paths).unwrap();
        let manifest = SoulManifest {
            id: "EVIL".to_string(),
            display_name: "Evil".to_string(),
            prompt_file: "..\\boot\\CAVEMAN.md".to_string(),
            description: String::new(),
            tags: Vec::new(),
            tools: Vec::new(),
            seen_tools: Vec::new(),
            memory_access: false,
            enabled: true,
        };
        write_manifest(&manifest_path(&paths.souls, "EVIL"), &manifest).unwrap();
        assert!(read_prompt_inner(&paths, "EVIL").is_err());
        let _ = fs::remove_dir_all(&paths.data_root);
    }
}
