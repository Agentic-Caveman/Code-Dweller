import { invoke } from "@tauri-apps/api/core";
import { getCurrentWebviewWindow } from "@tauri-apps/api/webviewWindow";
import {
  defaultWorkspaceLayout,
  prospectiveBrowserSurfaceRect,
  useWorkspaceLayoutStore,
  WORKSTATION_LAYOUT_ID,
  type WorkspaceLayoutNode,
} from "../stores/workspaceLayoutStore";

export type BrowserViewportSize = { width: number; height: number };

/** BrowserPanePanel measures its native hole in *physical* pixels. Predict
 * that same hole for a Browser tile opened in the current workstation, even
 * when Cave Workshop or a scheduled Pulse is running instead of Chat. */
export function prospectiveBrowserViewport(
  windowWidth: number,
  windowHeight: number,
  devicePixelRatio: number,
  layout: WorkspaceLayoutNode,
): BrowserViewportSize {
  const rect = prospectiveBrowserSurfaceRect(layout);
  // Match SessionWorkspaceLayout: 60px rail; new surface gets a 36px tab-group
  // header. BrowserPanePanel: 36px tab strip + 40px address bar, two 1px borders.
  const holeWidth = Math.max(1, (windowWidth - 60) * rect.width - 4);
  const holeHeight = Math.max(1, windowHeight * rect.height - 36 - 36 - 40 - 4);
  const scale = Number.isFinite(devicePixelRatio) && devicePixelRatio > 0 ? devicePixelRatio : 1;
  return {
    width: Math.max(320, Math.min(3840, Math.round(holeWidth * scale))),
    height: Math.max(240, Math.min(2160, Math.round(holeHeight * scale))),
  };
}

/** Publish the pane's would-be default size without opening a Browser surface.
 * Only the main window can establish it; detached panel windows cannot modify
 * the scheduled agent's default. All updates are serialized to avoid reverting
 * to a stale size if a resize happens while an IPC is in flight. */
export function installBrowserDefaultViewportSync(): () => void {
  if (!(globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__ ||
      getCurrentWebviewWindow().label !== "main") return () => undefined;
  let disposed = false;
  let scheduled = false;
  let sending = false;
  let pending: BrowserViewportSize | null = null;
  let lastSent = "";
  const flush = async () => {
    if (sending) return;
    sending = true;
    try {
      while (!disposed && pending) {
        const viewport = pending;
        pending = null;
        const key = `${viewport.width}x${viewport.height}`;
        if (key === lastSent) continue;
        try {
          await invoke("browser_pane_set_default_viewport", viewport);
          lastSent = key;
        } catch (error) {
          console.warn("[browser-pane] default viewport sync failed", error);
        }
      }
    } finally { sending = false; }
  };
  const refresh = () => {
    if (scheduled || disposed) return;
    scheduled = true;
    queueMicrotask(() => {
      scheduled = false;
      if (disposed) return;
      const layout = useWorkspaceLayoutStore.getState().layoutsBySession[WORKSTATION_LAYOUT_ID] ?? defaultWorkspaceLayout();
      pending = prospectiveBrowserViewport(window.innerWidth, window.innerHeight, window.devicePixelRatio, layout);
      void flush();
    });
  };
  window.addEventListener("resize", refresh);
  const unsubscribe = useWorkspaceLayoutStore.subscribe(refresh);
  refresh();
  return () => {
    disposed = true;
    unsubscribe();
    window.removeEventListener("resize", refresh);
  };
}
