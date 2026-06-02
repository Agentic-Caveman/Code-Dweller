import { create } from "zustand";
import { listenExecutionEvents, type ExecutionEvent } from "../ipc/executionStream";
import { browserStateSnapshot, type BrowserViewportState } from "../ipc/browserController";

interface BrowserControllerStore {
  state: BrowserViewportState | null;
  loaded: boolean;
  loading: boolean;
  error: string | null;
  load: () => Promise<BrowserViewportState>;
}

function isBrowserEvent(event: ExecutionEvent) {
  return (
    typeof event.type === "string" &&
    (event.type.startsWith("browser") || event.type.startsWith("debug"))
  );
}

let subscribed = false;

export const useBrowserControllerStore = create<BrowserControllerStore>((set, get) => ({
  state: null,
  loaded: false,
  loading: false,
  error: null,
  load: async () => {
    set({ loading: true, error: null });
    try {
      const snapshot = await browserStateSnapshot();
      set({ state: snapshot, loaded: true, loading: false, error: null });
      if (!subscribed) {
        subscribed = true;
        await listenExecutionEvents((event) => {
          if (isBrowserEvent(event)) void get().load().catch(() => undefined);
        });
      }
      return snapshot;
    } catch (error) {
      const message = error instanceof Error ? error.message : "browser controller unavailable";
      set({ loading: false, error: message });
      throw error;
    }
  },
}));
