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

/// `WebviewWindow` and the child `Webview` both hand back the same
/// `PlatformWebview`, but Tauri declares `with_webview` separately on each with
/// no shared trait. This bridges them so one capture path serves the app frame
/// and the docked browser surface alike.
pub(crate) trait WithPlatformWebview {
    fn with_platform_webview<F: FnOnce(tauri::webview::PlatformWebview) + Send + 'static>(
        &self,
        f: F,
    ) -> Result<(), String>;
}

impl WithPlatformWebview for tauri::WebviewWindow {
    fn with_platform_webview<F: FnOnce(tauri::webview::PlatformWebview) + Send + 'static>(
        &self,
        f: F,
    ) -> Result<(), String> {
        self.with_webview(f).map_err(|error| error.to_string())
    }
}

impl WithPlatformWebview for tauri::webview::Webview {
    fn with_platform_webview<F: FnOnce(tauri::webview::PlatformWebview) + Send + 'static>(
        &self,
        f: F,
    ) -> Result<(), String> {
        self.with_webview(f).map_err(|error| error.to_string())
    }
}

/// Width and height straight out of the PNG IHDR chunk.
///
/// Layout: 8-byte signature, 4-byte chunk length, 4-byte "IHDR" type, then
/// width and height as big-endian u32.
pub(crate) fn png_dimensions(png: &[u8]) -> Result<(u32, u32), String> {
    const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    if png.len() < 24 || png[..8] != SIGNATURE || &png[12..16] != b"IHDR" {
        return Err("capture did not return a PNG".to_string());
    }
    let width = u32::from_be_bytes([png[16], png[17], png[18], png[19]]);
    let height = u32::from_be_bytes([png[20], png[21], png[22], png[23]]);
    if width == 0 || height == 0 {
        return Err("capture returned a zero-sized image".to_string());
    }
    Ok((width, height))
}

#[cfg(test)]
mod frame_tests {
    use super::png_dimensions;

    fn ihdr(width: u32, height: u32) -> Vec<u8> {
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
        png.extend_from_slice(&13u32.to_be_bytes());
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&width.to_be_bytes());
        png.extend_from_slice(&height.to_be_bytes());
        png
    }

    #[test]
    fn reads_dimensions_from_the_raster() {
        assert_eq!(png_dimensions(&ihdr(1920, 1080)).unwrap(), (1920, 1080));
    }

    #[test]
    fn rejects_non_png_and_empty_rasters() {
        assert!(png_dimensions(b"not a png at all really").is_err());
        assert!(png_dimensions(&ihdr(0, 600)).is_err());
        assert!(png_dimensions(&[]).is_err());
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SavedCapture {
    pub file_path: String,
    pub bytes: usize,
}

/// Capture the current app frame as PNG. Windows-only; other platforms report
/// the capability as unavailable instead of pretending.
///
/// Takes `Webview`, **not** `WebviewWindow`. Tauri's `WebviewWindow` command
/// extraction calls `Window::is_webview_window()`, which requires every webview
/// in the window to share the window's label:
///
/// ```ignore
/// self.webviews().iter().all(|w| w.label() == self.label())
/// ```
///
/// The live browser surface adds a child webview to `main`, so that predicate
/// goes false and a `WebviewWindow` argument fails outright with "current
/// webview is not a WebviewWindow" — taking Cave Paintings down for as long as
/// the browser tab is open. `Webview` has no such requirement.
#[tauri::command]
pub async fn capture_app_frame(webview: tauri::Webview) -> Result<CapturedFrame, String> {
    let scale = webview
        .window()
        .scale_factor()
        .map_err(|error| format!("scale factor unavailable: {error}"))?;
    capture_frame_of(&webview, scale).await
}

/// Shared capture: raster plus the metadata Cave Paintings lays marks against.
async fn capture_frame_of<W: WithPlatformWebview>(
    target: &W,
    device_pixel_ratio: f64,
) -> Result<CapturedFrame, String> {
    let png = capture_webview_png(target).await?;
    // Marks are laid over the raster, so the raster's own dimensions are the
    // only ones guaranteed to correspond to the bytes being annotated.
    let (physical_width, physical_height) = png_dimensions(&png)?;
    Ok(CapturedFrame {
        png_base64: base64::engine::general_purpose::STANDARD.encode(&png),
        physical_width,
        physical_height,
        device_pixel_ratio,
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
async fn capture_webview_png<W: WithPlatformWebview>(window: &W) -> Result<Vec<u8>, String> {
    use std::sync::mpsc;
    use webview2_com::CapturePreviewCompletedHandler;
    use webview2_com::Microsoft::Web::WebView2::Win32::COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG;
    use windows::Win32::System::Com::StructuredStorage::CreateStreamOnHGlobal;
    use windows::Win32::System::Com::{IStream, STREAM_SEEK_SET};

    let (tx, rx) = mpsc::channel::<Result<Vec<u8>, String>>();

    window
        .with_platform_webview(move |webview| {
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
async fn capture_webview_png<W: WithPlatformWebview>(_window: &W) -> Result<Vec<u8>, String> {
    Err("frame capture is only available on Windows (WebView2)".to_string())
}
