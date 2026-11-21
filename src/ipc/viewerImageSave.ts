import { invoke } from "../diagnostics/transitionInstrumentation";

/** Save an app-hosted image using the OS Save As dialog, not WebView2's
 * unreliable HTML download behavior for data: image URLs. */
export function saveViewerImage(imageDataUrl: string, suggestedName: string): Promise<string | null> {
  if (!/^data:image\/(?:png|jpeg|webp|gif);base64,/i.test(imageDataUrl)) {
    return Promise.reject(new Error("This image isn't available as a local image for saving."));
  }
  return invoke<string | null>("save_viewer_image", { imageDataUrl, suggestedName });
}
