import { create } from "zustand";
import {
  listenFlintCapabilityRequests,
  type FlintCapabilityRequest,
} from "../ipc/flint";

/** WS-D airlock: queued grant-card requests, one card at a time. Duplicate
 *  requests for the same command collapse (a retry loop must not stack). */
interface FlintCapabilityStore {
  requests: FlintCapabilityRequest[];
  enqueue: (request: FlintCapabilityRequest) => void;
  remove: (request: FlintCapabilityRequest) => void;
}

let subscribedUnlisten: (() => void) | null = null;

export const useFlintCapabilityStore = create<FlintCapabilityStore>((set) => ({
  requests: [],

  enqueue: (request) =>
    set((state) => {
      const existingIndex = state.requests.findIndex(
        (existing) => existing.command === request.command,
      );
      if (existingIndex >= 0) {
        const requests = [...state.requests];
        requests[existingIndex] = request;
        return { requests };
      }
      return { requests: [...state.requests, request] };
    }),

  remove: (request) =>
    set((state) => ({
      // Remove only the exact request the card settled. If a same-command
      // revalidation request arrived while the grant/deny IPC was returning,
      // it replaced this object above and must remain visible.
      requests: state.requests.filter((existing) => existing !== request),
    })),
}));

export function ensureFlintCapabilitySubscription() {
  if (subscribedUnlisten) return;
  subscribedUnlisten = () => {};
  void listenFlintCapabilityRequests((request) => {
    useFlintCapabilityStore.getState().enqueue(request);
  }).then((unlisten) => {
    subscribedUnlisten = unlisten;
  });
}

if (import.meta.hot) {
  import.meta.hot.dispose(() => {
    subscribedUnlisten?.();
    subscribedUnlisten = null;
  });
}
