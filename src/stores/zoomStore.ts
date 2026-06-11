import { create } from "zustand";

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

function applyZoom(z: number) {
  document.documentElement.style.zoom = z === 1 ? "" : String(z);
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
