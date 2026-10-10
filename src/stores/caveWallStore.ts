import { create } from "zustand";

interface CaveWallState {
  openPaintingId: string | null;
  setOpenPaintingId: (id: string | null) => void;
}

/**
 * Navigation state for the Cave Wall surface.
 *
 * The CaveWallView itself is unmounted when the user switches to Chat, so its
 * local React state cannot remember which painting was open. Keeping only the
 * durable painting id here lets the editor remount from the persisted draft
 * without keeping hidden painting event handlers alive in the background.
 */
export const useCaveWallStore = create<CaveWallState>((set) => ({
  openPaintingId: null,
  setOpenPaintingId: (openPaintingId) => set({ openPaintingId }),
}));
