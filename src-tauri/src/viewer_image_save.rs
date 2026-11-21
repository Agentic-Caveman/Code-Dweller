//! Explicit Save As for images opened in the shared viewer. WebView2 does not
//! reliably download data: URLs using an HTML <a download> link, so the user
//! chooses a destination through the native dialog and Rust writes the bytes.
use base64::Engine;
use tauri::AppHandle;
use tauri_plugin_dialog::DialogExt;

const MAX_IMAGE_BYTES: usize = 64 * 1024 * 1024;

fn decode_image(data_url: &str) -> Result<(Vec<u8>, &'static str), String> {
    let (prefix, encoded) = data_url.split_once(',')
        .ok_or_else(|| "image must be a base64 data URL".to_string())?;
    let mime = prefix.strip_prefix("data:")
        .and_then(|value| value.strip_suffix(";base64"))
        .ok_or_else(|| "image must be a base64 data URL".to_string())?;
    if !matches!(mime, "image/png" | "image/jpeg" | "image/webp" | "image/gif") {
        return Err("unsupported image format".into());
    }
    if encoded.len() > (MAX_IMAGE_BYTES / 3 * 4 + 8) {
        return Err("image exceeds the 64 MB save limit".into());
    }
    let bytes = base64::engine::general_purpose::STANDARD.decode(encoded)
        .map_err(|_| "invalid image data".to_string())?;
    if bytes.is_empty() || bytes.len() > MAX_IMAGE_BYTES {
        return Err("image is empty or exceeds the 64 MB save limit".into());
    }
    let (actual_mime, extension, width, height) = crate::image_generation::sniff_image(&bytes)
        .ok_or_else(|| "image bytes are not a supported image".to_string())?;
    if actual_mime != mime || width == 0 || height == 0 {
        return Err("image data does not match its declared format".into());
    }
    Ok((bytes, extension))
}

fn safe_name(suggested: &str, extension: &str) -> String {
    let basename = suggested.replace('\\', "/");
    let basename = basename.rsplit('/').next().unwrap_or("");
    let stem = basename.rsplit_once('.').map_or(basename, |(stem, _)| stem);
    let stem = stem.chars().filter(|c| c.is_ascii_alphanumeric()
        || matches!(c, '-' | '_' | ' ')).take(100).collect::<String>();
    let stem = stem.trim().trim_matches('.');
    let stem = if stem.is_empty() { "image" } else { stem };
    format!("{stem}.{extension}")
}

/// A cancelled Save As dialog returns None, never a fabricated successful save.
#[tauri::command]
pub fn save_viewer_image(
    app: AppHandle,
    image_data_url: String,
    suggested_name: String,
) -> Result<Option<String>, String> {
    let (bytes, extension) = decode_image(&image_data_url)?;
    let chosen = app.dialog().file()
        .add_filter("Image", &[extension])
        .set_file_name(safe_name(&suggested_name, extension))
        .blocking_save_file();
    let Some(chosen) = chosen else { return Ok(None) };
    let path = chosen.into_path().map_err(|error| format!("invalid selected save path: {error}"))?;
    std::fs::write(&path, &bytes).map_err(|error| format!("could not save image: {error}"))?;
    Ok(Some(path.to_string_lossy().to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_image_bytes_and_uses_verified_extension() {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&400u32.to_be_bytes());
        png.extend_from_slice(&250u32.to_be_bytes());
        let url = format!("data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&png));
        let (decoded, extension) = decode_image(&url).unwrap();
        assert_eq!(decoded, png);
        assert_eq!(extension, "png");
        assert!(decode_image(&url.replace("image/png", "image/jpeg")).is_err());
        assert!(decode_image("data:text/html;base64,PGgxPg==").is_err());
        assert!(decode_image("data:image/png;base64,not-base64").is_err());
    }

    #[test]
    fn strips_path_traversal_and_forces_actual_file_extension() {
        assert_eq!(safe_name("C:\\Users\\test\\site.jpg", "png"), "site.png");
        assert_eq!(safe_name("../../evil.jpg", "png"), "evil.png");
        assert_eq!(safe_name("..", "png"), "image.png");
    }
}
