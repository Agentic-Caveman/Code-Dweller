//! Cave Paintings Phase 0: capture the main window's WebView frame.
//!
//! The overlay ("Paint the Cave") freezes what the user is looking at and lets
//! them annotate it. Capture goes through WebView2's `CapturePreview`, which
//! renders the current webview surface into a PNG without OS screen-capture
//! permissions and without including overlapping windows. Detached panel
//! windows are intentionally NOT part of this capture; the frontend warns
//! before capturing while any panel is detached.

use base64::Engine;
use serde::Serialize;
use std::path::PathBuf;
use tauri::State;

use crate::paths::CodeDwellerPaths;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CapturedFrame {
    pub png_base64: String,
    pub physical_width: u32,
    pub physical_height: u32,
    pub device_pixel_ratio: f64,
    pub captured_at: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedCapture {
    pub file_path: String,
    pub bytes: usize,
}

/// Capture the current webview frame as PNG. Windows-only; other platforms
/// report the capability as unavailable instead of pretending.
#[tauri::command]
pub async fn capture_app_frame(window: tauri::WebviewWindow) -> Result<CapturedFrame, String> {
    let scale = window
        .scale_factor()
        .map_err(|error| format!("scale factor unavailable: {error}"))?;
    let size = window
        .inner_size()
        .map_err(|error| format!("window size unavailable: {error}"))?;

    let png = capture_webview_png(&window).await?;

    Ok(CapturedFrame {
        png_base64: base64::engine::general_purpose::STANDARD.encode(&png),
        physical_width: size.width,
        physical_height: size.height,
        device_pixel_ratio: scale,
        captured_at: chrono::Utc::now().to_rfc3339(),
    })
}

/// Persist a baked (redactions burned in) capture under
/// `<data_root>/paintings/spike/`. Phase 0 export target; the real painting
/// directory contract replaces this in Phase 3.
#[tauri::command]
pub fn save_capture_spike(
    paths: State<'_, CodeDwellerPaths>,
    png_base64: String,
) -> Result<SavedCapture, String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(png_base64.as_bytes())
        .map_err(|error| format!("invalid png payload: {error}"))?;
    if bytes.is_empty() {
        return Err("empty capture payload".to_string());
    }

    let dir: PathBuf = paths.data_root.join("paintings").join("spike");
    std::fs::create_dir_all(&dir).map_err(|error| format!("create paintings dir: {error}"))?;
    let file_path = dir.join(format!(
        "capture-{}.png",
        chrono::Utc::now().format("%Y%m%dT%H%M%S%.3fZ")
    ));
    std::fs::write(&file_path, &bytes).map_err(|error| format!("write capture: {error}"))?;

    Ok(SavedCapture {
        file_path: file_path.to_string_lossy().to_string(),
        bytes: bytes.len(),
    })
}

/// Reveal a saved spike capture in the OS file browser. Only paths inside the
/// paintings spike directory are allowed; anything else is rejected.
#[tauri::command]
pub fn reveal_capture_spike(
    paths: State<'_, CodeDwellerPaths>,
    file_path: String,
) -> Result<(), String> {
    let spike_dir = paths
        .data_root
        .join("paintings")
        .join("spike")
        .canonicalize()
        .map_err(|error| format!("paintings dir unavailable: {error}"))?;
    let target = PathBuf::from(&file_path)
        .canonicalize()
        .map_err(|error| format!("capture not found: {error}"))?;
    if !target.starts_with(&spike_dir) {
        return Err("path is outside the paintings spike directory".to_string());
    }
    #[cfg(target_os = "windows")]
    {
        std::process::Command::new("explorer")
            .arg("/select,")
            .arg(&target)
            .spawn()
            .map_err(|error| format!("reveal in explorer: {error}"))?;
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = target;
        return Err("reveal is only wired for Windows in the spike".to_string());
    }
    #[allow(unreachable_code)]
    Ok(())
}

#[cfg(windows)]
async fn capture_webview_png(window: &tauri::WebviewWindow) -> Result<Vec<u8>, String> {
    use std::sync::mpsc;
    use webview2_com::CapturePreviewCompletedHandler;
    use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG;
    use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
    use windows::Win32::System::Com::{IStream, STREAM_SEEK_SET};

    let (tx, rx) = mpsc::channel::<Result<Vec<u8>, String>>();

    window
        .with_webview(move |webview| {
            let send = |result: Result<Vec<u8>, String>| {
                let _ = tx.send(result);
            };
            // SAFETY: with_webview runs on the main/UI thread that owns the
            // WebView2 COM objects; the completion handler fires on the same
            // thread via the message loop.
            unsafe {
                let outcome = (|| -> Result<(), String> {
                    let controller = webview.controller();
                    let core = controller
                        .CoreWebView2()
                        .map_err(|error| format!("CoreWebView2 unavailable: {error}"))?;
                    let stream: IStream =
                        CreateStreamOnHGlobal(windows::Win32::Foundation::HGLOBAL::default(), true)
                            .map_err(|error| format!("create stream: {error}"))?;
                    let read_stream = stream.clone();
                    let tx_done = tx.clone();
                    let handler = CapturePreviewCompletedHandler::create(Box::new(move |result| {
                        let payload = (|| -> Result<Vec<u8>, String> {
                            result.map_err(|error| format!("CapturePreview failed: {error}"))?;
                            read_stream
                                .Seek(0, STREAM_SEEK_SET, None)
                                .map_err(|error| format!("seek capture stream: {error}"))?;
                            let mut data: Vec<u8> = Vec::new();
                            let mut chunk = [0u8; 65536];
                            loop {
                                let mut read: u32 = 0;
                                let hr = read_stream.Read(
                                    chunk.as_mut_ptr() as *mut core::ffi::c_void,
                                    chunk.len() as u32,
                                    Some(&mut read as *mut u32),
                                );
                                if read == 0 {
                                    break;
                                }
                                data.extend_from_slice(&chunk[..read as usize]);
                                if hr.is_err() {
                                    break;
                                }
                            }
                            if data.is_empty() {
                                return Err("capture produced no bytes".to_string());
                            }
                            Ok(data)
                        })();
                        let _ = tx_done.send(payload);
                        Ok(())
                    }));
                    core.CapturePreview(
                        COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
                        &stream,
                        &handler,
                    )
                    .map_err(|error| format!("CapturePreview call: {error}"))?;
                    Ok(())
                })();
                if let Err(error) = outcome {
                    send(Err(error));
                }
            }
        })
        .map_err(|error| format!("with_webview failed: {error}"))?;

    tokio::task::spawn_blocking(move || {
        rx.recv_timeout(std::time::Duration::from_secs(10))
            .map_err(|_| "capture timed out".to_string())
    })
    .await
    .map_err(|error| format!("capture task failed: {error}"))??
}

#[cfg(not(windows))]
async fn capture_webview_png(_window: &tauri::WebviewWindow) -> Result<Vec<u8>, String> {
    Err("frame capture is only available on Windows (WebView2)".to_string())
}
