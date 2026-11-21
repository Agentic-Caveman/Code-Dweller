import { create } from "zustand";

export type CenterStagePayload =
  | { kind: "code"; path: string; content: string; language?: string; sessionId?: string }
  | { kind: "diff"; path: string; diff: string }
  // Plain prose with no file behind it — a reasoning stream expanded out of a
  // chat bubble. `title` rather than `path` because there is nothing to open.
  | { kind: "text"; title: string; content: string };

/** Header label for a payload, whatever kind it is. */
export function centerStageHeading(payload: CenterStagePayload): string {
  return payload.kind === "text" ? payload.title : payload.path;
}

/**
 * Expand a reasoning stream into the read-only center stage. A reasoning stream
 * routinely runs past what a chat bubble's scroll box can serve — six figures of
 * characters is ordinary — so it gets the same overlay the viewport opens code
 * into. Defined here rather than in a component so every surface that renders
 * reasoning shares one entry point, and so the prop identity stays stable.
 */
export function openReasoningCenterStage(content: string): void {
  useCenterStageStore.getState().openCenterStage({ kind: "text", title: "Reasoning", content });
}

interface CenterStageStore {
  payload: CenterStagePayload | null;
  openCenterStage: (payload: CenterStagePayload) => void;
  closeCenterStage: () => void;
}

export const useCenterStageStore = create<CenterStageStore>((set) => ({
  payload: null,
  openCenterStage: (payload) => set({ payload }),
  closeCenterStage: () => set({ payload: null }),
}));
