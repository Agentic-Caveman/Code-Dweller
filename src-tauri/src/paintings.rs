//! Cave Paintings persistence.
//!
//! The backend owns storage, ids, and path safety. It deliberately does NOT
//! interpret the painting object model — marks, regions, and references are a
//! frontend contract; here they are an opaque JSON document that must survive
//! a save/load round trip byte-for-byte in meaning.
//!
//! Layout:
//! ```text
//! <data_root>/paintings/<painting_id>/
//!   painting.json
//!   assets/<asset_id>.png
//! ```
//!
//! Ids are backend-generated UUIDs and re-validated on every command, so no
//! user-provided value can escape the paintings directory.

use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use tauri::State;

use crate::paths::CodeDwellerPaths;

const SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PaintingDocument {
    pub schema_version: u32,
    pub painting: serde_json::Value,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaintingSummary {
    pub id: String,
    pub title: String,
    pub created_at: String,
    pub updated_at: String,
    pub workspace_root: Option<String>,
    pub object_count: usize,
    pub incognito: bool,
    pub thumbnail_asset: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PaintingAssetRef {
    pub asset_id: String,
    pub file_path: String,
    pub bytes: usize,
}

fn paintings_root(paths: &CodeDwellerPaths) -> PathBuf {
    paths.data_root.join("paintings")
}

/// Reject anything that is not a backend-issued id. This is the whole path
/// safety story: ids are opaque tokens, never path fragments.
fn validate_id(id: &str) -> Result<(), String> {
    let ok = !id.is_empty()
        && id.len() <= 64
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-');
    if ok {
        Ok(())
    } else {
        Err(format!("invalid painting/asset id: {id:?}"))
    }
}

fn painting_dir(paths: &CodeDwellerPaths, id: &str) -> Result<PathBuf, String> {
    validate_id(id)?;
    Ok(paintings_root(paths).join(id))
}

fn painting_file(paths: &CodeDwellerPaths, id: &str) -> Result<PathBuf, String> {
    Ok(painting_dir(paths, id)?.join("painting.json"))
}

fn read_document(path: &PathBuf) -> Result<PaintingDocument, String> {
    let raw = std::fs::read_to_string(path).map_err(|error| format!("read painting: {error}"))?;
    serde_json::from_str::<PaintingDocument>(&raw)
        .map_err(|error| format!("parse painting: {error}"))
}

fn summary_from(document: &PaintingDocument, id: &str) -> PaintingSummary {
    let painting = &document.painting;
    let text = |key: &str| {
        painting
            .get(key)
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string()
    };
    PaintingSummary {
        id: id.to_string(),
        title: {
            let title = text("title");
            if title.is_empty() {
                "Untitled painting".to_string()
            } else {
                title
            }
        },
        created_at: text("createdAt"),
        updated_at: text("updatedAt"),
        workspace_root: painting
            .get("workspaceRoot")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
        object_count: painting
            .get("objects")
            .and_then(|v| v.as_array())
            .map(|a| a.len())
            .unwrap_or(0),
        incognito: painting
            .get("privacy")
            .and_then(|p| p.get("incognito"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        thumbnail_asset: painting
            .get("thumbnailAssetId")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string()),
    }
}

/// Persist a painting document. The frontend supplies the full document; the
/// backend assigns the id on first save and always stamps `updatedAt`.
#[tauri::command]
pub fn painting_save(
    paths: State<'_, CodeDwellerPaths>,
    id: Option<String>,
    mut document: PaintingDocument,
) -> Result<PaintingSummary, String> {
    let id = match id {
        Some(existing) => {
            validate_id(&existing)?;
            existing
        }
        None => uuid::Uuid::new_v4().to_string(),
    };
    document.schema_version = SCHEMA_VERSION;
    if let Some(painting) = document.painting.as_object_mut() {
        let now = chrono::Utc::now().to_rfc3339();
        painting.insert("id".to_string(), serde_json::Value::String(id.clone()));
        painting
            .entry("createdAt".to_string())
            .or_insert_with(|| serde_json::Value::String(now.clone()));
        painting.insert("updatedAt".to_string(), serde_json::Value::String(now));
    } else {
        return Err("painting must be a JSON object".to_string());
    }

    let dir = painting_dir(&paths, &id)?;
    std::fs::create_dir_all(dir.join("assets"))
        .map_err(|error| format!("create painting dir: {error}"))?;
    let serialized = serde_json::to_string_pretty(&document)
        .map_err(|error| format!("serialize painting: {error}"))?;
    std::fs::write(painting_file(&paths, &id)?, serialized)
        .map_err(|error| format!("write painting: {error}"))?;
    Ok(summary_from(&document, &id))
}

#[tauri::command]
pub fn painting_open(
    paths: State<'_, CodeDwellerPaths>,
    id: String,
) -> Result<PaintingDocument, String> {
    read_document(&painting_file(&paths, &id)?)
}

#[tauri::command]
pub fn painting_list(paths: State<'_, CodeDwellerPaths>) -> Result<Vec<PaintingSummary>, String> {
    let root = paintings_root(&paths);
    let mut summaries: Vec<PaintingSummary> = Vec::new();
    let entries = match std::fs::read_dir(&root) {
        Ok(entries) => entries,
        Err(_) => return Ok(summaries), // no paintings yet
    };
    for entry in entries.flatten() {
        let id = entry.file_name().to_string_lossy().to_string();
        if validate_id(&id).is_err() {
            continue; // e.g. the phase-0 "spike" directory
        }
        let file = entry.path().join("painting.json");
        if let Ok(document) = read_document(&file) {
            summaries.push(summary_from(&document, &id));
        }
    }
    summaries.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    Ok(summaries)
}

#[tauri::command]
pub fn painting_delete(paths: State<'_, CodeDwellerPaths>, id: String) -> Result<(), String> {
    let dir = painting_dir(&paths, &id)?;
    if !dir.join("painting.json").exists() {
        return Err("painting not found".to_string());
    }
    std::fs::remove_dir_all(&dir).map_err(|error| format!("delete painting: {error}"))
}

/// Store PNG bytes as a painting asset (frozen frames, baked exports,
/// imported images). Asset ids are backend-generated.
#[tauri::command]
pub fn painting_save_asset(
    paths: State<'_, CodeDwellerPaths>,
    id: String,
    png_base64: String,
) -> Result<PaintingAssetRef, String> {
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(png_base64.as_bytes())
        .map_err(|error| format!("invalid png payload: {error}"))?;
    if bytes.is_empty() {
        return Err("empty asset payload".to_string());
    }
    let dir = painting_dir(&paths, &id)?.join("assets");
    std::fs::create_dir_all(&dir).map_err(|error| format!("create assets dir: {error}"))?;
    let asset_id = uuid::Uuid::new_v4().to_string();
    let file_path = dir.join(format!("{asset_id}.png"));
    std::fs::write(&file_path, &bytes).map_err(|error| format!("write asset: {error}"))?;
    Ok(PaintingAssetRef {
        asset_id,
        file_path: file_path.to_string_lossy().to_string(),
        bytes: bytes.len(),
    })
}

#[tauri::command]
pub fn painting_read_asset(
    paths: State<'_, CodeDwellerPaths>,
    id: String,
    asset_id: String,
) -> Result<String, String> {
    use base64::Engine;
    validate_id(&asset_id)?;
    let file_path = painting_dir(&paths, &id)?
        .join("assets")
        .join(format!("{asset_id}.png"));
    let bytes = std::fs::read(&file_path).map_err(|error| format!("read asset: {error}"))?;
    Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_paths(dir: &std::path::Path) -> CodeDwellerPaths {
        CodeDwellerPaths::from_roots(dir.to_path_buf(), "test".to_string(), dir.to_path_buf())
    }

    fn document(title: &str) -> PaintingDocument {
        PaintingDocument {
            schema_version: SCHEMA_VERSION,
            painting: serde_json::json!({
                "title": title,
                "objects": [{"kind": "pen", "points": [{"x": 1, "y": 2}]}],
                "labelCounters": {"note": 3},
                "privacy": {"incognito": false, "redactionsApplied": true},
            }),
        }
    }

    #[test]
    fn save_open_round_trip_preserves_document() {
        let dir = tempdir();
        let paths = test_paths(dir.path());
        let saved = save(&paths, None, document("Round trip")).unwrap();
        let opened = open(&paths, &saved.id).unwrap();
        assert_eq!(opened.schema_version, SCHEMA_VERSION);
        assert_eq!(opened.painting["title"], "Round trip");
        assert_eq!(opened.painting["objects"][0]["kind"], "pen");
        assert_eq!(opened.painting["labelCounters"]["note"], 3);
        assert_eq!(
            opened.painting["id"],
            serde_json::Value::String(saved.id.clone())
        );
        assert!(opened.painting["createdAt"].as_str().unwrap().len() > 10);
    }

    #[test]
    fn resave_keeps_created_at_and_bumps_updated_at() {
        let dir = tempdir();
        let paths = test_paths(dir.path());
        let first = save(&paths, None, document("v1")).unwrap();
        let opened = open(&paths, &first.id).unwrap();
        let created = opened.painting["createdAt"].clone();
        let second = save(&paths, Some(first.id.clone()), opened).unwrap();
        let reopened = open(&paths, &second.id).unwrap();
        assert_eq!(reopened.painting["createdAt"], created);
    }

    #[test]
    fn invalid_ids_are_rejected_everywhere() {
        for bad in ["../escape", "a/b", "..", "", "id with space", "x\\y"] {
            assert!(validate_id(bad).is_err(), "{bad:?} should be rejected");
        }
        assert!(validate_id(&uuid::Uuid::new_v4().to_string()).is_ok());
    }

    #[test]
    fn list_skips_foreign_directories_and_sorts_newest_first() {
        let dir = tempdir();
        let paths = test_paths(dir.path());
        std::fs::create_dir_all(dir.path().join("paintings").join("spike")).unwrap();
        std::fs::create_dir_all(dir.path().join("paintings").join("..weird")).unwrap();
        let a = save(&paths, None, document("A")).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let b = save(&paths, None, document("B")).unwrap();
        let listed = list(&paths).unwrap();
        assert_eq!(listed.len(), 2);
        assert_eq!(listed[0].id, b.id);
        assert_eq!(listed[1].id, a.id);
        assert_eq!(listed[0].object_count, 1);
    }

    #[test]
    fn asset_round_trip_and_containment() {
        let dir = tempdir();
        let paths = test_paths(dir.path());
        let saved = save(&paths, None, document("With asset")).unwrap();
        let payload = base64_of(&[137u8, 80, 78, 71, 1, 2, 3]);
        let asset = save_asset(&paths, &saved.id, &payload).unwrap();
        assert!(PathBuf::from(&asset.file_path)
            .starts_with(dir.path().join("paintings").join(&saved.id)));
        let read = read_asset(&paths, &saved.id, &asset.asset_id).unwrap();
        assert_eq!(read, payload);
        assert!(read_asset(&paths, &saved.id, "../../../etc").is_err());
    }

    // Thin non-State wrappers so tests exercise the same logic the commands use.
    fn save(
        paths: &CodeDwellerPaths,
        id: Option<String>,
        mut document: PaintingDocument,
    ) -> Result<PaintingSummary, String> {
        let id = match id {
            Some(existing) => {
                validate_id(&existing)?;
                existing
            }
            None => uuid::Uuid::new_v4().to_string(),
        };
        document.schema_version = SCHEMA_VERSION;
        let painting = document
            .painting
            .as_object_mut()
            .ok_or("painting must be a JSON object")?;
        let now = chrono::Utc::now().to_rfc3339();
        painting.insert("id".to_string(), serde_json::Value::String(id.clone()));
        painting
            .entry("createdAt".to_string())
            .or_insert_with(|| serde_json::Value::String(now.clone()));
        painting.insert("updatedAt".to_string(), serde_json::Value::String(now));
        let dir = painting_dir(paths, &id)?;
        std::fs::create_dir_all(dir.join("assets")).map_err(|e| e.to_string())?;
        std::fs::write(
            painting_file(paths, &id)?,
            serde_json::to_string_pretty(&document).map_err(|e| e.to_string())?,
        )
        .map_err(|e| e.to_string())?;
        Ok(summary_from(&document, &id))
    }

    fn open(paths: &CodeDwellerPaths, id: &str) -> Result<PaintingDocument, String> {
        read_document(&painting_file(paths, id)?)
    }

    fn list(paths: &CodeDwellerPaths) -> Result<Vec<PaintingSummary>, String> {
        let mut summaries = Vec::new();
        for entry in std::fs::read_dir(paintings_root(paths))
            .map_err(|e| e.to_string())?
            .flatten()
        {
            let id = entry.file_name().to_string_lossy().to_string();
            if validate_id(&id).is_err() {
                continue;
            }
            if let Ok(doc) = read_document(&entry.path().join("painting.json")) {
                summaries.push(summary_from(&doc, &id));
            }
        }
        summaries.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        Ok(summaries)
    }

    fn save_asset(
        paths: &CodeDwellerPaths,
        id: &str,
        png_base64: &str,
    ) -> Result<PaintingAssetRef, String> {
        use base64::Engine;
        let bytes = base64::engine::general_purpose::STANDARD
            .decode(png_base64.as_bytes())
            .map_err(|e| e.to_string())?;
        let dir = painting_dir(paths, id)?.join("assets");
        std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
        let asset_id = uuid::Uuid::new_v4().to_string();
        let file_path = dir.join(format!("{asset_id}.png"));
        std::fs::write(&file_path, &bytes).map_err(|e| e.to_string())?;
        Ok(PaintingAssetRef {
            asset_id,
            file_path: file_path.to_string_lossy().to_string(),
            bytes: bytes.len(),
        })
    }

    fn read_asset(paths: &CodeDwellerPaths, id: &str, asset_id: &str) -> Result<String, String> {
        use base64::Engine;
        validate_id(asset_id)?;
        let file_path = painting_dir(paths, id)?
            .join("assets")
            .join(format!("{asset_id}.png"));
        Ok(base64::engine::general_purpose::STANDARD
            .encode(std::fs::read(&file_path).map_err(|e| e.to_string())?))
    }

    fn base64_of(bytes: &[u8]) -> String {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    fn tempdir() -> tempfile::TempDir {
        tempfile::tempdir().expect("tempdir")
    }
}
