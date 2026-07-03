use crate::{
    commands::{CommandError, CommandResult},
    paths::CodeDwellerPaths,
};
use serde::{Deserialize, Serialize};
use std::fs;
use tauri::State;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GenerationConfig {
    pub temperature: f64,
    /// 0 means "auto" — follow the context window length. Positive value is user-set.
    pub max_tokens: u32,
    pub top_k: u32,
    pub top_p: f64,
    pub min_p: f64,
    pub repeat_penalty: f64,
    pub presence_penalty: f64,
    #[serde(default)]
    pub stop: Vec<String>,
}

impl Default for GenerationConfig {
    fn default() -> Self {
        Self {
            temperature: 0.7,
            max_tokens: 0,
            top_k: 40,
            top_p: 0.95,
            min_p: 0.05,
            repeat_penalty: 1.1,
            presence_penalty: 0.0,
            stop: vec![],
        }
    }
}

fn config_path(paths: &CodeDwellerPaths) -> std::path::PathBuf {
    paths.config.join("generation-config.json")
}

fn normalize(raw: serde_json::Value) -> GenerationConfig {
    let defaults = GenerationConfig::default();
    let temperature = raw
        .get("temperature")
        .and_then(|v| v.as_f64())
        .unwrap_or(defaults.temperature);
    let max_tokens = raw
        .get("maxTokens")
        .and_then(|v| v.as_u64())
        .map(|v| v as u32)
        .unwrap_or(defaults.max_tokens);
    let top_k = raw
        .get("topK")
        .and_then(|v| v.as_u64())
        .map(|v| v as u32)
        .unwrap_or(defaults.top_k);
    let top_p = raw
        .get("topP")
        .and_then(|v| v.as_f64())
        .unwrap_or(defaults.top_p);
    let min_p = raw
        .get("minP")
        .and_then(|v| v.as_f64())
        .unwrap_or(defaults.min_p);
    let repeat_penalty = raw
        .get("repeatPenalty")
        .and_then(|v| v.as_f64())
        .unwrap_or(defaults.repeat_penalty);
    let presence_penalty = raw
        .get("presencePenalty")
        .and_then(|v| v.as_f64())
        .unwrap_or(defaults.presence_penalty);
    let stop = raw
        .get("stop")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|s| s.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default();
    GenerationConfig {
        temperature,
        max_tokens,
        top_k,
        top_p,
        min_p,
        repeat_penalty,
        presence_penalty,
        stop,
    }
}

#[tauri::command]
pub fn load_generation_config(paths: State<'_, CodeDwellerPaths>) -> GenerationConfig {
    let path = config_path(paths.inner());
    if !path.exists() {
        return GenerationConfig::default();
    }
    fs::read_to_string(&path)
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
        .map(normalize)
        .unwrap_or_default()
}

#[tauri::command]
pub fn save_generation_config(
    paths: State<'_, CodeDwellerPaths>,
    config: GenerationConfig,
) -> CommandResult<GenerationConfig> {
    fs::create_dir_all(&paths.config)
        .map_err(|e| CommandError::ModelProfileFailed(format!("create config dir: {e}")))?;
    let body = serde_json::to_vec_pretty(&config).map_err(|e| {
        CommandError::ModelProfileFailed(format!("serialize generation config: {e}"))
    })?;
    fs::write(config_path(paths.inner()), &body).map_err(|e| {
        CommandError::ModelProfileFailed(format!("write generation-config.json: {e}"))
    })?;
    Ok(config)
}
