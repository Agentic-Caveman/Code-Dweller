import { create } from "zustand";
import { getCurrentWebview } from "@tauri-apps/api/webview";
import { currentMonitor, getCurrentWindow } from "@tauri-apps/api/window";
import {
  displayNormalizationForMonitor,
  relativeZoomForLegacyAbsolute,
  relativeZoomForPreviousBaseline,
} from "../lib/displayScale";

interface ZoomStore {
  /** User preference, relative to the current display's normalized baseline. */
  zoom: number;
  /** Automatic monitor normalization (1440 logical px = 100%). */
  displayScale: number;
  /** WebView zoom actually applied: user preference × display normalization. */
  effectiveZoom: number;
  normalizationReady: boolean;
  setZoom: (z: number) => void;
  step: (delta: number) => void;
  reset: () => void;
}

const LEGACY_STORAGE_KEY = "cd_ui_zoom";
const OLD_PREFERENCE_STORAGE_KEY = "cd_ui_zoom_preference_v2";
const PREFERENCE_STORAGE_KEY = "cd_ui_zoom_preference_v3";
// Accommodate the smallest migrated v2 zoom (0.5 / 1.5) without a size jump.
const MIN = 0.3;
const MAX = 2;
const MIN_EFFECTIVE = 0.25;
const MAX_EFFECTIVE = 3;
const STEP = 0.1;

function clamp(v: number) {
  // Preserve the previous rendered size accurately during migration instead
  // of rounding a v2 100% preference up from 66.67% to 70%.
  return Math.round(Math.min(MAX, Math.max(MIN, v)) * 10_000) / 10_000;
}

function clampEffective(v: number) {
  return Math.min(MAX_EFFECTIVE, Math.max(MIN_EFFECTIVE, v));
}

function parseStored(key: string): number | null {
  try {
    const raw = localStorage.getItem(key);
    if (!raw) return null;
    const value = Number.parseFloat(raw);
    return Number.isFinite(value) ? value : null;
  } catch {
    return null;
  }
}

const storedPreference = parseStored(PREFERENCE_STORAGE_KEY);
const previousPreference = storedPreference == null ? parseStored(OLD_PREFERENCE_STORAGE_KEY) : null;
let legacyAbsolutePending = storedPreference == null && previousPreference == null
  ? parseStored(LEGACY_STORAGE_KEY) : null;
const initialZoom = clamp(storedPreference ??
  (previousPreference == null ? legacyAbsolutePending ?? 1 : relativeZoomForPreviousBaseline(previousPreference)));

function isTauri() {
  return "__TAURI_INTERNALS__" in globalThis;
}

function persistPreference(userZoom: number, effectiveZoom: number) {
  try {
    localStorage.setItem(PREFERENCE_STORAGE_KEY, String(userZoom));
    // Keep the v2 preference compatible with a rollback to the previous
    // 2160px baseline. The v3 preference remains authoritative here.
    localStorage.setItem(OLD_PREFERENCE_STORAGE_KEY, String(userZoom * 1.5));
    // Keep the legacy absolute value current so rolling back to an older build
    // preserves the visible size rather than interpreting the relative value.
    localStorage.setItem(LEGACY_STORAGE_KEY, String(effectiveZoom));
  } catch {
    // Storage is a convenience; zooming itself must still work.
  }
}

/**
 * Zoom the WebView, not the document. `effectiveZoom` is already normalized
 * for the current display; the user-facing percentage remains independent.
 */
function applyWebviewZoom(effectiveZoom: number) {
  const value = clampEffective(effectiveZoom);
  if (isTauri()) {
    void getCurrentWebview()
      .setZoom(value)
      .catch((error) => console.warn("[zoom] setZoom failed:", error));
  } else if (typeof document !== "undefined") {
    document.documentElement.style.zoom = value === 1 ? "" : String(value);
  }
}

export const useZoomStore = create<ZoomStore>((set, get) => ({
  zoom: initialZoom,
  displayScale: 1,
  effectiveZoom: initialZoom,
  normalizationReady: false,
  setZoom: (z) => {
    legacyAbsolutePending = null;
    const zoom = clamp(z);
    const effectiveZoom = clampEffective(zoom * get().displayScale);
    applyWebviewZoom(effectiveZoom);
    persistPreference(zoom, effectiveZoom);
    set({ zoom, effectiveZoom });
  },
  step: (delta) => {
    get().setZoom(Math.round((get().zoom + delta * STEP) * 10_000) / 10_000);
  },
  reset: () => {
    get().setZoom(1);
  },
}));

// Preserve the old absolute zoom until the first monitor query completes. This
// avoids a startup flash and lets migration keep the user's current visible
// size exactly on the display where the upgrade occurs.
applyWebviewZoom(initialZoom);

async function refreshDisplayNormalization() {
  if (!isTauri()) {
    useZoomStore.setState({ normalizationReady: true });
    return;
  }
  try {
    const monitor = await currentMonitor();
    if (!monitor) return;
    const displayScale = displayNormalizationForMonitor(monitor.size.height, monitor.scaleFactor);
    const state = useZoomStore.getState();
    let zoom = state.zoom;

    if (legacyAbsolutePending != null) {
      zoom = clamp(relativeZoomForLegacyAbsolute(legacyAbsolutePending, displayScale));
      legacyAbsolutePending = null;
    }

    const effectiveZoom = clampEffective(zoom * displayScale);
    applyWebviewZoom(effectiveZoom);
    persistPreference(zoom, effectiveZoom);
    useZoomStore.setState({
      zoom,
      displayScale,
      effectiveZoom,
      normalizationReady: true,
    });
  } catch (error) {
    console.warn("[zoom] display normalization failed:", error);
    useZoomStore.setState({ normalizationReady: true });
  }
}

let refreshTimer: number | null = null;
function scheduleDisplayRefresh() {
  if (typeof window === "undefined") return;
  if (refreshTimer !== null) window.clearTimeout(refreshTimer);
  refreshTimer = window.setTimeout(() => {
    refreshTimer = null;
    void refreshDisplayNormalization();
  }, 120);
}

void refreshDisplayNormalization();

if (isTauri()) {
  const appWindow = getCurrentWindow();
  void appWindow.onMoved(scheduleDisplayRefresh).catch((error) =>
    console.warn("[zoom] monitor move listener failed:", error),
  );
  void appWindow.onScaleChanged(scheduleDisplayRefresh).catch((error) =>
    console.warn("[zoom] monitor scale listener failed:", error),
  );
}
