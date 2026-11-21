//! User-chosen reasoning by exact model identity and access path.
//! This is backend-owned because delegated/background runs do not depend on
//! whether the WebView is mounted. An absent entry means model-default Auto.

use std::{collections::BTreeMap, sync::Mutex};

use crate::{commands::{CommandError, CommandResult}, paths::CodeDwellerPaths};

const FILENAME: &str = "model-reasoning-memory.json";
static WRITE_LOCK: Mutex<()> = Mutex::new(());

pub(crate) fn key(kind: &str, provider: &str, model: &str) -> String {
    // Match the canonical model catalog's access-path identity. The model ID
    // remains case-sensitive and is never truncated or guessed from a label.
    let kind = if kind == "api_key" { "frontier" } else { kind };
    let provider = if kind == "local" { "local" } else { provider };
    format!("{kind}:{provider}:{model}")
}

fn path(paths: &CodeDwellerPaths) -> std::path::PathBuf {
    paths.config.join(FILENAME)
}

fn entries(paths: &CodeDwellerPaths) -> CommandResult<BTreeMap<String, String>> {
    let file = path(paths);
    let content = match std::fs::read_to_string(&file) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(CommandError::PreferencesFailed(format!("read reasoning memory: {error}"))),
    };
    serde_json::from_str(&content).map_err(|error| {
        CommandError::PreferencesFailed(format!("parse reasoning memory: {error}"))
    })
}

pub(crate) fn recall(paths: &CodeDwellerPaths, key: &str) -> CommandResult<Option<String>> {
    Ok(entries(paths)?.remove(key))
}

pub(crate) fn remember(paths: &CodeDwellerPaths, key: &str, choice: &str) -> CommandResult<()> {
    let _guard = WRITE_LOCK.lock().map_err(|error| CommandError::PreferencesFailed(format!("lock reasoning memory: {error}")))?;
    let mut data = entries(paths)?;
    data.insert(key.to_string(), choice.to_string());
    let bytes = serde_json::to_vec_pretty(&data).map_err(|error| CommandError::PreferencesFailed(format!("serialize reasoning memory: {error}")))?;
    crate::soul_defaults::atomic_write(&path(paths), &bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_exact_model_provider_and_connection_independently() {
        let root = std::env::temp_dir().join(format!("cd-reasoning-memory-{}", uuid::Uuid::new_v4()));
        let paths = CodeDwellerPaths::from_roots(root.clone(), "test".into(), root);
        let api = key("frontier", "openai", "gpt-6-luna");
        assert_eq!(key("api_key", "openai", "gpt-6-luna"), api);
        let account = key("subscription", "chatgpt", "gpt-6-luna");
        let local = key("local", "local", "model.gguf");
        assert_eq!(recall(&paths, &api).unwrap(), None);
        remember(&paths, &api, "high").unwrap();
        remember(&paths, &account, "max").unwrap();
        remember(&paths, &local, "on").unwrap();
        assert_eq!(recall(&paths, &api).unwrap().as_deref(), Some("high"));
        assert_eq!(recall(&paths, &account).unwrap().as_deref(), Some("max"));
        assert_eq!(recall(&paths, &local).unwrap().as_deref(), Some("on"));
        remember(&paths, &api, "").unwrap();
        assert_eq!(recall(&paths, &api).unwrap().as_deref(), Some(""));
        assert_eq!(recall(&paths, &account).unwrap().as_deref(), Some("max"));
    }
}
