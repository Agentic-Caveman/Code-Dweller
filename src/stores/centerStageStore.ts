import { create } from "zustand";

export type CenterStagePayload =
  | { kind: "code"; path: string; content: string; language?: string }
  | { kind: "diff"; path: string; diff: string };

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
