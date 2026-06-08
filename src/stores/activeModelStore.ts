import { useEffect } from "react";
import { create } from "zustand";
import {
  inferenceActivateSubscriptionModel,
  inferenceClearRoute,
  inferenceGetStatus,
  type InferenceStatus,
} from "../ipc/inference";

interface ActiveModelStore {
  status: InferenceStatus | null;
  refresh: () => Promise<InferenceStatus | null>;
  activateSubscriptionModel: (modelId: string) => Promise<InferenceStatus | null>;
  clearRoute: () => Promise<InferenceStatus | null>;
}

// The active chat model is whatever inference_get_status resolves: the local
// sidecar when no route is set, or the active frontier/subscription route. A
// single shared poll keeps every indicator + the composer picker in sync.
export const useActiveModelStore = create<ActiveModelStore>((set) => ({
  status: null,

  refresh: async () => {
    try {
      const status = await inferenceGetStatus();
      set({ status });
      return status;
    } catch {
      return null;
    }
  },

  activateSubscriptionModel: async (modelId: string) => {
    const status = await inferenceActivateSubscriptionModel(modelId);
    set({ status });
    return status;
  },

  clearRoute: async () => {
    try {
      const status = await inferenceClearRoute();
      set({ status });
      return status;
    } catch {
      return null;
    }
  },
}));

let pollerInterval: number | null = null;
let pollerSubscribers = 0;

export function useActiveModelPoller() {
  useEffect(() => {
    pollerSubscribers++;
    if (pollerSubscribers === 1 && !pollerInterval) {
      void useActiveModelStore.getState().refresh();
      pollerInterval = window.setInterval(
        () => void useActiveModelStore.getState().refresh(),
        4000,
      ) as unknown as number;
    }
    return () => {
      pollerSubscribers--;
      if (pollerSubscribers === 0 && pollerInterval) {
        window.clearInterval(pollerInterval);
        pollerInterval = null;
      }
    };
  }, []);
}
