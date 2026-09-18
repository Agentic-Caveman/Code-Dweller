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
  remove: (command: string) => void;
}

let subscribedUnlisten: (() => void) | null = null;

export const useFlintCapabilityStore = create<FlintCapabilityStore>((set) => ({
  requests: [],

  enqueue: (request) =>
    set((state) => {
      if (state.requests.some((existing) => existing.command === request.command)) return state;
      return { requests: [...state.requests, request] };
    }),

  remove: (command) =>
    set((state) => ({
      requests: state.requests.filter((request) => request.command !== command),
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
