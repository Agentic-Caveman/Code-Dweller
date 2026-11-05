use crate::{image_generation::sniff_image, paths::CodeDwellerPaths};
use base64::Engine;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf};
use tauri::State;

const SUPPORTED_IMAGE_TYPES: [(&str, &str); 3] = [
    ("image/png", "png"),
    ("image/jpeg", "jpg"),
    ("image/webp", "webp"),
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionImageAssetRef {
    pub asset_id: String,
    pub session_id: String,
    pub sha256: String,
    pub byte_length: usize,
    pub mime_type: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionImageAssetData {
    pub asset_id: String,
    pub session_id: String,
    pub sha256: String,
    pub byte_length: usize,
    pub mime_type: String,
    pub width: u32,
    pub height: u32,
    pub image_base64: String,
}

fn validate_id<'a>(id: &'a str, kind: &str) -> Result<&'a str, String> {
    let id = id.trim();
    if id.is_empty()
        || !id
            .chars()
            .all(|character| character.is_alphanumeric() || character == '-' || character == '_')
    {
        return Err(format!("invalid {kind} id"));
    }
    Ok(id)
}

fn image_extension(mime_type: &str) -> Result<&'static str, String> {
    SUPPORTED_IMAGE_TYPES
        .iter()
        .find_map(|(supported_mime, extension)| {
            (*supported_mime == mime_type).then_some(*extension)
        })
        .ok_or_else(|| "unsupported image MIME type".to_string())
}

fn attachment_root(paths: &CodeDwellerPaths, session_id: &str) -> PathBuf {
    paths
        .sessions
        .join("images")
        .join(session_id)
        .join("attachments")
}

fn asset_path(
    paths: &CodeDwellerPaths,
    session_id: &str,
    asset_id: &str,
    extension: &str,
) -> PathBuf {
    attachment_root(paths, session_id).join(format!("{asset_id}.{extension}"))
}

fn asset_ref(
    session_id: &str,
    asset_id: &str,
    mime_type: &str,
    bytes: &[u8],
) -> Result<SessionImageAssetRef, String> {
    let (actual_mime_type, _, width, height) =
        sniff_image(bytes).ok_or_else(|| "invalid image payload".to_string())?;
    if actual_mime_type != mime_type {
        return Err("image payload does not match declared MIME type".to_string());
    }
    if width == 0 || height == 0 {
        return Err("invalid image dimensions".to_string());
    }
    Ok(SessionImageAssetRef {
        asset_id: asset_id.to_string(),
        session_id: session_id.to_string(),
        sha256: format!("{:x}", Sha256::digest(bytes)),
        byte_length: bytes.len(),
        mime_type: mime_type.to_string(),
        width,
        height,
    })
}

pub(crate) fn save_asset(
    paths: &CodeDwellerPaths,
    session_id: &str,
    image_base64: &str,
    mime_type: &str,
) -> Result<SessionImageAssetRef, String> {
    let session_id = validate_id(session_id, "session")?;
    let extension = image_extension(mime_type)?;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(image_base64.as_bytes())
        .map_err(|_| "invalid image payload".to_string())?;
    if bytes.is_empty() {
        return Err("empty image payload".to_string());
    }

    let asset_id = uuid::Uuid::new_v4().to_string();
    let reference = asset_ref(session_id, &asset_id, mime_type, &bytes)?;
    fs::create_dir_all(attachment_root(paths, session_id))
        .map_err(|_| "failed to create image asset directory".to_string())?;
    fs::write(
        asset_path(paths, session_id, &asset_id, extension),
        &bytes,
    )
    .map_err(|_| "failed to write image asset".to_string())?;
    Ok(reference)
}

/// Load one asset's bytes. Public to the crate because the inference layer
/// rehydrates parked image attachments at request-assembly time — session JSON
/// holds only the reference.
pub(crate) fn read_asset(
    paths: &CodeDwellerPaths,
    session_id: &str,
    asset_id: &str,
) -> Result<SessionImageAssetData, String> {
    let session_id = validate_id(session_id, "session")?;
    let asset_id = validate_id(asset_id, "asset")?;
    let root = attachment_root(paths, session_id);
    let canonical_root = root
        .canonicalize()
        .map_err(|_| "image asset not found".to_string())?;
    let (candidate, mime_type) = SUPPORTED_IMAGE_TYPES
        .iter()
        .find_map(|(mime_type, extension)| {
            let candidate = asset_path(paths, session_id, asset_id, extension);
            candidate.is_file().then_some((candidate, *mime_type))
        })
        .ok_or_else(|| "image asset not found".to_string())?;
    let canonical_candidate = candidate
        .canonicalize()
        .map_err(|_| "image asset not found".to_string())?;
    if !canonical_candidate.starts_with(&canonical_root) {
        return Err("invalid image asset location".to_string());
    }

    let bytes = fs::read(canonical_candidate)
        .map_err(|_| "failed to read image asset".to_string())?;
    let reference = asset_ref(session_id, asset_id, mime_type, &bytes)?;
    Ok(SessionImageAssetData {
        asset_id: reference.asset_id,
        session_id: reference.session_id,
        sha256: reference.sha256,
        byte_length: reference.byte_length,
        mime_type: reference.mime_type,
        width: reference.width,
        height: reference.height,
        image_base64: base64::engine::general_purpose::STANDARD.encode(bytes),
    })
}

fn delete_asset(
    paths: &CodeDwellerPaths,
    session_id: &str,
    asset_id: &str,
) -> Result<(), String> {
    let session_id = validate_id(session_id, "session")?;
    let asset_id = validate_id(asset_id, "asset")?;
    let root = attachment_root(paths, session_id);
    let canonical_root = match root.canonicalize() {
        Ok(root) => root,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err("failed to resolve image asset directory".to_string()),
    };

    for (_, extension) in SUPPORTED_IMAGE_TYPES {
        let candidate = asset_path(paths, session_id, asset_id, extension);
        let canonical_candidate = match candidate.canonicalize() {
            Ok(candidate) => candidate,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(_) => return Err("failed to resolve image asset".to_string()),
        };
        if !canonical_candidate.starts_with(&canonical_root) {
            return Err("invalid image asset location".to_string());
        }
        fs::remove_file(canonical_candidate)
            .map_err(|_| "failed to delete image asset".to_string())?;
    }
    Ok(())
}

#[tauri::command]
pub fn session_image_asset_save(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
    image_base64: String,
    mime_type: String,
) -> Result<SessionImageAssetRef, String> {
    save_asset(&paths, &session_id, &image_base64, &mime_type)
}

#[tauri::command]
pub fn session_image_asset_read(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
    asset_id: String,
) -> Result<SessionImageAssetData, String> {
    read_asset(&paths, &session_id, &asset_id)
}

#[tauri::command]
pub fn session_image_asset_delete(
    paths: State<'_, CodeDwellerPaths>,
    session_id: String,
    asset_id: String,
) -> Result<(), String> {
    delete_asset(&paths, &session_id, &asset_id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::paths::CodeDwellerPaths;
    use base64::Engine;

    fn test_paths(root: &std::path::Path) -> CodeDwellerPaths {
        CodeDwellerPaths::from_roots(
            root.to_path_buf(),
            "test".to_string(),
            root.to_path_buf(),
        )
    }

    fn decoded_png_bytes() -> Vec<u8> {
        let mut bytes = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        bytes.extend_from_slice(&13u32.to_be_bytes());
        bytes.extend_from_slice(b"IHDR");
        bytes.extend_from_slice(&640u32.to_be_bytes());
        bytes.extend_from_slice(&480u32.to_be_bytes());
        bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
        bytes.extend_from_slice(&[0u8; 64]);
        bytes
    }

    fn tiny_png_base64() -> String {
        base64::engine::general_purpose::STANDARD.encode(decoded_png_bytes())
    }

    fn gif_bytes() -> Vec<u8> {
        b"GIF89a\x01\x00\x01\x00".to_vec()
    }

    fn zero_dimension_png_base64() -> String {
        let mut bytes = decoded_png_bytes();
        bytes[16..24].fill(0);
        base64::engine::general_purpose::STANDARD.encode(bytes)
    }

    #[test]
    fn save_and_read_round_trip_returns_reference_metadata_and_bytes() {
        let root = tempfile::tempdir().unwrap();
        let paths = test_paths(root.path());
        let input = tiny_png_base64();

        let saved = save_asset(&paths, "session-1", &input, "image/png").unwrap();
        let loaded = read_asset(&paths, "session-1", &saved.asset_id).unwrap();

        assert_eq!(loaded.image_base64, input);
        assert_eq!(saved.mime_type, "image/png");
        assert_eq!(saved.byte_length, decoded_png_bytes().len());
        assert_eq!((saved.width, saved.height), (640, 480));
        assert_eq!(
            saved.sha256,
            "c6e9b287ea74f8add1483b36cf2b9831059011e15bd9e85a0b2fc87ebb66a136"
        );
    }

    #[test]
    fn save_rejects_unsupported_mime_and_invalid_session_ids() {
        let root = tempfile::tempdir().unwrap();
        let paths = test_paths(root.path());

        assert!(save_asset(&paths, "session-1", &tiny_png_base64(), "image/gif").is_err());
        assert!(save_asset(&paths, "../escape", &tiny_png_base64(), "image/png").is_err());
    }

    #[test]
    fn save_rejects_supported_mime_when_the_bytes_are_a_different_format() {
        let root = tempfile::tempdir().unwrap();
        let paths = test_paths(root.path());

        assert!(save_asset(&paths, "session-1", &tiny_png_base64(), "image/jpeg").is_err());
        assert!(save_asset(&paths, "session-1", &tiny_png_base64(), "image/webp").is_err());
        let gif = base64::engine::general_purpose::STANDARD.encode(gif_bytes());
        assert!(save_asset(&paths, "session-1", &gif, "image/png").is_err());
    }

    #[test]
    fn save_rejects_zero_dimensions_and_malformed_payloads() {
        let root = tempfile::tempdir().unwrap();
        let paths = test_paths(root.path());

        assert!(save_asset(
            &paths,
            "session-1",
            &zero_dimension_png_base64(),
            "image/png"
        )
        .is_err());
        let malformed = base64::engine::general_purpose::STANDARD.encode(b"not an image");
        assert!(save_asset(&paths, "session-1", &malformed, "image/png").is_err());
    }

    #[test]
    fn read_rejects_stored_bytes_that_do_not_match_the_asset_extension() {
        let root = tempfile::tempdir().unwrap();
        let paths = test_paths(root.path());
        let saved = save_asset(&paths, "session-1", &tiny_png_base64(), "image/png").unwrap();
        fs::write(
            asset_path(&paths, "session-1", &saved.asset_id, "png"),
            gif_bytes(),
        )
        .unwrap();

        assert!(read_asset(&paths, "session-1", &saved.asset_id).is_err());
    }

    #[test]
    fn read_rejects_path_traversal_and_unknown_asset_ids() {
        let root = tempfile::tempdir().unwrap();
        let paths = test_paths(root.path());

        assert!(read_asset(&paths, "session-1", "../escape").is_err());
        assert!(read_asset(&paths, "session-1", "missing").is_err());
    }

    #[test]
    fn delete_removes_only_the_scoped_asset_and_is_idempotent() {
        let root = tempfile::tempdir().unwrap();
        let paths = test_paths(root.path());
        let session_1_asset =
            save_asset(&paths, "session-1", &tiny_png_base64(), "image/png").unwrap();
        let session_2_asset =
            save_asset(&paths, "session-2", &tiny_png_base64(), "image/png").unwrap();

        delete_asset(&paths, "session-1", &session_1_asset.asset_id).unwrap();

        assert!(read_asset(&paths, "session-1", &session_1_asset.asset_id).is_err());
        assert!(read_asset(&paths, "session-2", &session_2_asset.asset_id).is_ok());
        delete_asset(&paths, "session-1", &session_1_asset.asset_id).unwrap();
    }

    #[test]
    fn delete_rejects_session_and_asset_id_traversal() {
        let root = tempfile::tempdir().unwrap();
        let paths = test_paths(root.path());
        let saved = save_asset(&paths, "session-1", &tiny_png_base64(), "image/png").unwrap();

        assert!(delete_asset(&paths, "../escape", &saved.asset_id).is_err());
        assert!(delete_asset(&paths, "session-1", "../escape").is_err());
        assert!(read_asset(&paths, "session-1", &saved.asset_id).is_ok());
    }

    #[test]
    fn saved_asset_path_stays_under_the_session_attachment_root() {
        let root = tempfile::tempdir().unwrap();
        let paths = test_paths(root.path());

        let saved = save_asset(&paths, "session-1", &tiny_png_base64(), "image/png").unwrap();
        let path = asset_path(&paths, "session-1", &saved.asset_id, "png");

        assert!(path.starts_with(root.path().join("sessions/images/session-1/attachments")));
    }

    #[test]
    fn permanent_session_image_cleanup_removes_attachments_without_touching_other_sessions() {
        let root = tempfile::tempdir().unwrap();
        let paths = test_paths(root.path());

        save_asset(&paths, "session-1", &tiny_png_base64(), "image/png").unwrap();
        let session_2_image = tiny_png_base64();
        let session_2_asset = save_asset(&paths, "session-2", &session_2_image, "image/png").unwrap();

        crate::image_generation::remove_session_images(&paths, "session-1").unwrap();

        assert!(!paths.sessions.join("images/session-1").exists());
        assert!(paths.sessions.join("images/session-2").exists());

        let retained = read_asset(&paths, "session-2", &session_2_asset.asset_id).unwrap();
        assert_eq!(retained.image_base64, session_2_image);
        assert_eq!(retained.sha256, session_2_asset.sha256);
        assert_eq!(retained.byte_length, session_2_asset.byte_length);
        assert_eq!(retained.mime_type, session_2_asset.mime_type);
        assert_eq!((retained.width, retained.height), (session_2_asset.width, session_2_asset.height));
    }
}
