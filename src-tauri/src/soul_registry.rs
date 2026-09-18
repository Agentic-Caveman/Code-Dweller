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
};
use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf};
use tauri::State;

use sha2::{Digest, Sha256};
pub const CAVEMAN_ID: &str = "CAVEMAN";

/// Souls the task pipeline depends on structurally (intake triage and the
/// structural lanes). Editable, but never disabled or deleted from the Workshop.
const STRUCTURAL_SOULS: &[&str] = &[];

fn registry_err(message: String) -> CommandError {
    CommandError::SoulRegistryFailed(message)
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
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SoulPromptView {
    pub id: String,
    pub path: String,
    pub content: String,
    pub exists: bool,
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
    if id == CAVEMAN_ID {
        return Ok(paths.boot.join("CAVEMAN.md"));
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

fn view_for_manifest(paths: &CodeDwellerPaths, manifest: &SoulManifest) -> SoulView {
    let prompt_exists = prompt_path_for(paths, &manifest.id, &manifest.prompt_file)
        .map(|path| path.exists())
        .unwrap_or(false);
    SoulView {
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
    }
}

fn caveman_view(paths: &CodeDwellerPaths) -> SoulView {
    SoulView {
        id: CAVEMAN_ID.to_string(),
        display_name: "CAVEMAN.md".to_string(),
        description: "The soul the main agent runs on. Baseline voice, method, and boundaries; worker souls inherit its posture.".to_string(),
        prompt_file: "CAVEMAN.md".to_string(),
        prompt_exists: paths.boot.join("CAVEMAN.md").exists(),
        tags: vec!["canon".to_string()],
        tools: Vec::new(),
        permitted_tools: Vec::new(),
        memory_access: true,
        enabled: true,
        canonical: true,
        structural: true,
    }
}

fn list_inner(paths: &CodeDwellerPaths) -> CommandResult<Vec<SoulView>> {
    // Idempotent: seeds missing defaults and adopts orphan cavemen/*.md files
    // dropped on disk since the last bootstrap. Never touches existing bodies.
    ensure_seeded(paths)?;

    let mut views = vec![caveman_view(paths)];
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
    views.extend(manifests.iter().map(|m| view_for_manifest(paths, m)));
    Ok(views)
}

#[tauri::command]
pub fn soul_registry_list(paths: State<'_, CodeDwellerPaths>) -> CommandResult<Vec<SoulView>> {
    list_inner(paths.inner())
}

fn read_prompt_inner(paths: &CodeDwellerPaths, id: &str) -> CommandResult<SoulPromptView> {
    let prompt_file = if id == CAVEMAN_ID {
        "CAVEMAN.md".to_string()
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
    let prompt_file = if id == CAVEMAN_ID {
        "CAVEMAN.md".to_string()
    } else {
        load_manifest(paths, id)?.prompt_file
    };
    let path = prompt_path_for(paths, id, &prompt_file)?;
    atomic_write(&path, content.as_bytes())?;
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
    if id == CAVEMAN_ID {
        return Err(registry_err(
            "CAVEMAN has no manifest; only its prompt is editable".to_string(),
        ));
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
    Ok(view_for_manifest(paths, &manifest))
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
    if id == CAVEMAN_ID {
        return Err(registry_err("CAVEMAN is reserved".to_string()));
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
    Ok(view_for_manifest(paths, &manifest))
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
    fn list_seeds_defaults_and_puts_caveman_first() {
        let paths = temp_paths("list");
        let views = list_inner(&paths).unwrap();
        assert_eq!(views[0].id, CAVEMAN_ID);
        assert!(views[0].canonical);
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
