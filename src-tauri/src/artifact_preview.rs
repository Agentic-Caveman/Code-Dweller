//! Rendered preview for HTML deliverables.
//!
//! The main window's CSP is deliberately strict (`frame-src 'none'`,
//! `script-src 'self'`), so an artifact page can never render inside the chat
//! webview — a srcdoc iframe would be blocked outright and would inherit the
//! no-inline-script policy anyway. Instead a dedicated `artifact-preview`
//! window loads the file through the `artifactpreview` custom protocol, which
//! serves it with a `Content-Security-Policy: sandbox allow-scripts` response
//! header: the page's own scripts run, but the document has an opaque origin —
//! no storage, no same-origin access, and no Tauri IPC. The main app CSP is
//! untouched.

use crate::commands::{CommandError, CommandResult};
use crate::paths::CodeDwellerPaths;
use percent_encoding::{percent_decode_str, utf8_percent_encode, NON_ALPHANUMERIC};
use std::fs;
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Manager, State, WebviewUrl, WebviewWindowBuilder};

const WINDOW_LABEL: &str = "artifact-preview";
pub(crate) const PROTOCOL: &str = "artifactpreview";
/// Scripts may run; everything else stays locked. The opaque origin this
/// directive forces is the isolation boundary — do not add allow-same-origin.
const PREVIEW_CSP: &str = "sandbox allow-scripts allow-modals";

/// The preview lane serves exactly one self-contained document per request.
/// Relative subresources intentionally 404 — a deliverable that needs sibling
/// assets is opened externally instead.
const PREVIEW_EXTS: [&str; 2] = ["html", "htm"];

/// Canonicalized path when `raw` names an existing HTML file inside the data
/// root or the project source root; a human-readable refusal otherwise.
pub(crate) fn validate_preview_path(
    paths: &CodeDwellerPaths,
    raw: &str,
) -> Result<PathBuf, String> {
    let candidate = PathBuf::from(raw.trim());
    if raw.trim().is_empty() || !candidate.is_absolute() {
        return Err("preview path must be an absolute path".to_string());
    }
    let extension = candidate
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| ext.to_ascii_lowercase())
        .unwrap_or_default();
    if !PREVIEW_EXTS.contains(&extension.as_str()) {
        return Err(format!(
            "only {} files can be previewed (got .{extension})",
            PREVIEW_EXTS.join("/")
        ));
    }
    let canonical = fs::canonicalize(&candidate)
        .map_err(|error| format!("preview target unavailable: {error}"))?;
    if !canonical.is_file() {
        return Err("preview target is not a file".to_string());
    }
    let permitted = [&paths.data_root, &paths.source_root]
        .iter()
        .filter_map(|root| fs::canonicalize(root).ok())
        .any(|root| canonical.starts_with(&root));
    if !permitted {
        return Err(
            "preview target must live inside the data root or the project source root"
                .to_string(),
        );
    }
    Ok(canonical)
}

fn preview_url(path: &Path) -> Result<tauri::Url, String> {
    let encoded = utf8_percent_encode(&path.to_string_lossy(), NON_ALPHANUMERIC).to_string();
    format!("http://{PROTOCOL}.localhost/?path={encoded}")
        .parse()
        .map_err(|error| format!("preview url: {error}"))
}

/// Open (or refocus) the dedicated preview window on the given artifact.
#[tauri::command]
pub async fn artifact_preview_open(
    app: AppHandle,
    paths: State<'_, CodeDwellerPaths>,
    path: String,
) -> CommandResult<()> {
    let canonical =
        validate_preview_path(&paths, &path).map_err(CommandError::BrowserFailed)?;
    let url = preview_url(&canonical).map_err(CommandError::BrowserFailed)?;
    if let Some(window) = app.get_webview_window(WINDOW_LABEL) {
        window
            .navigate(url)
            .map_err(|error| CommandError::BrowserFailed(format!("navigate preview: {error}")))?;
        let _ = window.set_focus();
        return Ok(());
    }
    WebviewWindowBuilder::new(&app, WINDOW_LABEL, WebviewUrl::External(url))
        .title("Artifact Preview — Code Dweller")
        .inner_size(1120.0, 860.0)
        .build()
        .map_err(|error| CommandError::BrowserFailed(format!("open preview window: {error}")))?;
    Ok(())
}

/// Open the artifact with the system default handler (the user's browser for
/// .html). Same validation lane as the preview window; no frontend opener
/// scope needed.
#[tauri::command]
pub async fn artifact_open_external(
    paths: State<'_, CodeDwellerPaths>,
    path: String,
) -> CommandResult<()> {
    let canonical =
        validate_preview_path(&paths, &path).map_err(CommandError::BrowserFailed)?;
    tauri_plugin_opener::open_path(canonical.to_string_lossy().as_ref(), None::<&str>)
        .map_err(|error| CommandError::BrowserFailed(format!("open in browser: {error}")))
}

fn text_response(status: u16, message: &str) -> tauri::http::Response<Vec<u8>> {
    tauri::http::Response::builder()
        .status(status)
        .header("Content-Type", "text/plain; charset=utf-8")
        .header("Content-Security-Policy", PREVIEW_CSP)
        .body(message.as_bytes().to_vec())
        .unwrap_or_else(|_| tauri::http::Response::new(Vec::new()))
}

fn requested_path(uri_query: Option<&str>) -> Option<String> {
    let query = uri_query?;
    query.split('&').find_map(|pair| {
        let (key, value) = pair.split_once('=')?;
        if key != "path" {
            return None;
        }
        percent_decode_str(value)
            .decode_utf8()
            .ok()
            .map(|decoded| decoded.to_string())
    })
}

/// `artifactpreview://` handler: validate, read, and serve the single HTML
/// document under the sandboxing CSP.
pub(crate) fn protocol_response(
    app: &AppHandle,
    request: &tauri::http::Request<Vec<u8>>,
) -> tauri::http::Response<Vec<u8>> {
    let Some(paths) = app.try_state::<CodeDwellerPaths>() else {
        return text_response(500, "app paths not initialized yet");
    };
    let Some(raw_path) = requested_path(request.uri().query()) else {
        return text_response(400, "missing path query parameter");
    };
    let canonical = match validate_preview_path(&paths, &raw_path) {
        Ok(path) => path,
        Err(reason) => return text_response(404, &reason),
    };
    match fs::read(&canonical) {
        Ok(bytes) => tauri::http::Response::builder()
            .status(200)
            .header("Content-Type", "text/html; charset=utf-8")
            .header("Content-Security-Policy", PREVIEW_CSP)
            .body(bytes)
            .unwrap_or_else(|_| text_response(500, "response build failed")),
        Err(error) => text_response(404, &format!("read failed: {error}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_paths() -> (CodeDwellerPaths, PathBuf, PathBuf) {
        let unique = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let data_root = std::env::temp_dir().join(format!("cd-artifact-preview-data-{unique}"));
        let source_root = std::env::temp_dir().join(format!("cd-artifact-preview-src-{unique}"));
        fs::create_dir_all(&data_root).unwrap();
        fs::create_dir_all(&source_root).unwrap();
        let paths = CodeDwellerPaths::from_roots(
            data_root.clone(),
            "test".to_string(),
            source_root.clone(),
        );
        (paths, data_root, source_root)
    }

    #[test]
    fn accepts_html_inside_permitted_roots_only() {
        let (paths, data_root, source_root) = temp_paths();
        let inside_data = data_root.join("the_cave").join("page.html");
        fs::create_dir_all(inside_data.parent().unwrap()).unwrap();
        fs::write(&inside_data, "<!doctype html>").unwrap();
        let inside_source = source_root.join("demo.htm");
        fs::write(&inside_source, "<!doctype html>").unwrap();
        let outside = std::env::temp_dir().join(format!(
            "cd-artifact-preview-outside-{}.html",
            std::process::id()
        ));
        fs::write(&outside, "<!doctype html>").unwrap();

        assert!(validate_preview_path(&paths, &inside_data.to_string_lossy()).is_ok());
        assert!(validate_preview_path(&paths, &inside_source.to_string_lossy()).is_ok());
        let refusal =
            validate_preview_path(&paths, &outside.to_string_lossy()).expect_err("outside root");
        assert!(refusal.contains("data root"));
        fs::remove_file(outside).ok();
    }

    #[test]
    fn rejects_non_html_missing_and_relative_paths() {
        let (paths, data_root, _source_root) = temp_paths();
        let text = data_root.join("notes.txt");
        fs::write(&text, "plain").unwrap();
        assert!(validate_preview_path(&paths, &text.to_string_lossy())
            .expect_err("non-html")
            .contains("html"));
        assert!(validate_preview_path(
            &paths,
            &data_root.join("missing.html").to_string_lossy()
        )
        .expect_err("missing file")
        .contains("unavailable"));
        assert!(validate_preview_path(&paths, "relative/page.html")
            .expect_err("relative")
            .contains("absolute"));
        assert!(validate_preview_path(&paths, "").is_err());
    }

    #[test]
    fn traversal_cannot_escape_permitted_roots() {
        let (paths, data_root, _source_root) = temp_paths();
        let outside = std::env::temp_dir().join(format!(
            "cd-artifact-preview-escape-{}.html",
            std::process::id()
        ));
        fs::write(&outside, "<!doctype html>").unwrap();
        let sneaky = data_root.join("..").join(
            outside.file_name().unwrap(),
        );
        assert!(validate_preview_path(&paths, &sneaky.to_string_lossy()).is_err());
        fs::remove_file(outside).ok();
    }

    #[test]
    fn query_path_extraction_decodes_percent_encoding() {
        assert_eq!(
            requested_path(Some("path=E%3A%5Cthe%5Fcave%5Cpage%2Ehtml")),
            Some(r"E:\the_cave\page.html".to_string())
        );
        assert_eq!(requested_path(Some("other=1")), None);
        assert_eq!(requested_path(None), None);
    }
}
