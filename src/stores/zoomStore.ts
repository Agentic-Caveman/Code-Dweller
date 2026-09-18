import { create } from "zustand";
import { getCurrentWebview } from "@tauri-apps/api/webview";

interface ZoomStore {
  zoom: number;
  setZoom: (z: number) => void;
  step: (delta: number) => void;
  reset: () => void;
}

const STORAGE_KEY = "cd_ui_zoom";
const MIN = 0.7;
const MAX = 1.5;
const STEP = 0.1;

function clamp(v: number) {
  return Math.round(Math.min(MAX, Math.max(MIN, v)) * 10) / 10;
}

function loadZoom(): number {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    return raw ? clamp(parseFloat(raw)) : 1;
  } catch {
    return 1;
  }
}

/**
 * Zoom the webview, not the document.
 *
 * This used to be `documentElement.style.zoom`. CSS zoom scales layout but
 * leaves viewport units resolving against the *unzoomed* window, so every
 * `vh`/`vw`-sized box was multiplied by the zoom factor and overflowed the
 * window — most visibly the plan tasks panel (`h-[calc(100vh-5rem)]`, pinned
 * `top-16`), whose resume footer fell off the bottom of the screen at any zoom
 * above 100%. It also made `getBoundingClientRect()` disagree with layout
 * `clientWidth`/`clientHeight`, which the Cave Wall surface has to compensate
 * for by hand (see `surfaceCoordinateConversion.ts`).
 *
 * The webview's own zoom re-resolves the viewport, so `vh` tracks what is
 * actually on screen and `devicePixelRatio` carries the factor for anything
 * converting to physical pixels. Every panel route loads this module, so each
 * webview zooms itself to the shared stored value.
 *
 * A plain browser (the Puppeteer verification harness, `vite dev` outside
 * Tauri) has no webview to zoom and keeps the CSS fallback.
 */
function applyZoom(z: number) {
  if ("__TAURI_INTERNALS__" in globalThis) {
    void getCurrentWebview()
      .setZoom(z)
      .catch((error) => console.warn("[zoom] setZoom failed:", error));
  } else {
    document.documentElement.style.zoom = z === 1 ? "" : String(z);
  }
  localStorage.setItem(STORAGE_KEY, String(z));
}

const initial = loadZoom();
applyZoom(initial);

export const useZoomStore = create<ZoomStore>((set, get) => ({
  zoom: initial,
  setZoom: (z) => {
    const v = clamp(z);
    applyZoom(v);
    set({ zoom: v });
  },
  step: (delta) => {
    const v = clamp(get().zoom + delta * STEP);
    applyZoom(v);
    set({ zoom: v });
  },
  reset: () => {
    applyZoom(1);
    set({ zoom: 1 });
  },
}));
