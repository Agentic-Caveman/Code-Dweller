import { create } from "zustand";
import {
  cancelSubscriptionDeviceFlow,
  disconnectSubscription,
  getSubscriptionStatus,
  listSubscriptionModels,
  startSubscriptionDeviceFlow,
  type ChatGptSubscriptionModel,
  type SubscriptionStatus,
} from "../ipc/subscription";

const SUBSCRIPTION_REFRESH_STALE_MS = 30_000;
let statusRefreshInFlight: Promise<SubscriptionStatus | null> | null = null;
let modelsRefreshInFlight: Promise<ChatGptSubscriptionModel[]> | null = null;

function errorMessage(error: unknown) {
  if (error instanceof Error) return error.message;
  if (typeof error === "object" && error && "message" in error) return String((error as { message?: unknown }).message);
  return "Subscription command failed.";
}

interface SubscriptionStore {
  status: SubscriptionStatus | null;
  models: ChatGptSubscriptionModel[];
  statusHydrated: boolean;
  modelsHydrated: boolean;
  statusLastRefreshAt: number;
  modelsLastRefreshAt: number;
  isStatusLoading: boolean;
  isModelsLoading: boolean;
  isStatusRefreshing: boolean;
  isModelsRefreshing: boolean;
  statusMessage: string | null;
  error: string | null;
  refresh: (options?: { force?: boolean }) => Promise<SubscriptionStatus | null>;
  refreshModels: (options?: { force?: boolean }) => Promise<ChatGptSubscriptionModel[]>;
  startDeviceFlow: () => Promise<SubscriptionStatus>;
  cancelDeviceFlow: () => Promise<SubscriptionStatus>;
  disconnect: () => Promise<SubscriptionStatus>;
}

// Every Frontier provider card used to instantiate its own useSubscription hook,
// so opening the Frontier tab fired six concurrent subscription_get_status /
// subscription_list_models calls — each a synchronous keyring + file read on the
// UI thread. Backing the hook with a single shared store collapses that to one.
export const useSubscriptionStore = create<SubscriptionStore>((set, get) => ({
  status: null,
  models: [],
  statusHydrated: false,
  modelsHydrated: false,
  statusLastRefreshAt: 0,
  modelsLastRefreshAt: 0,
  isStatusLoading: false,
  isModelsLoading: false,
  isStatusRefreshing: false,
  isModelsRefreshing: false,
  statusMessage: null,
  error: null,

  refresh: async (options) => {
    const current = get();
    const now = Date.now();
    if (!options?.force && current.status && current.statusHydrated && now - current.statusLastRefreshAt < SUBSCRIPTION_REFRESH_STALE_MS) {
      return current.status;
    }

    if (statusRefreshInFlight) return statusRefreshInFlight;

    statusRefreshInFlight = (async () => {
      const hasCachedStatus = Boolean(get().status);
      set({ isStatusLoading: !hasCachedStatus, isStatusRefreshing: hasCachedStatus, error: null });
      try {
        const s = await getSubscriptionStatus();
        set({
          status: s,
          statusHydrated: true,
          statusLastRefreshAt: Date.now(),
          isStatusLoading: false,
          isStatusRefreshing: false,
          error: null,
        });
        return s;
      } catch {
        set({ isStatusLoading: false, isStatusRefreshing: false });
        return get().status;
      } finally {
        statusRefreshInFlight = null;
      }
    })();

    return statusRefreshInFlight;
  },

  refreshModels: async (options) => {
    const current = get();
    const now = Date.now();
    if (!options?.force && current.modelsHydrated && now - current.modelsLastRefreshAt < SUBSCRIPTION_REFRESH_STALE_MS) {
      return current.models;
    }

    if (modelsRefreshInFlight) return modelsRefreshInFlight;

    modelsRefreshInFlight = (async () => {
      const hasCachedModels = get().modelsHydrated;
      set({ isModelsLoading: !hasCachedModels, isModelsRefreshing: hasCachedModels, error: null });
      try {
        const m = await listSubscriptionModels();
        set({
          models: m,
          modelsHydrated: true,
          modelsLastRefreshAt: Date.now(),
          isModelsLoading: false,
          isModelsRefreshing: false,
          error: null,
        });
        return m;
      } catch {
        set({ isModelsLoading: false, isModelsRefreshing: false });
        return get().models;
      } finally {
        modelsRefreshInFlight = null;
      }
    })();

    return modelsRefreshInFlight;
  },

  startDeviceFlow: async () => {
    try {
      const s = await startSubscriptionDeviceFlow();
      set({ status: s, statusMessage: s.pendingAuth ? "Device flow pending" : "Subscription updated", error: null });
      void get().refreshModels({ force: true });
      return s;
    } catch (e) {
      set({ error: errorMessage(e) });
      throw e;
    }
  },

  cancelDeviceFlow: async () => {
    try {
      const s = await cancelSubscriptionDeviceFlow();
      set({ status: s, statusMessage: "Device flow canceled", error: null });
      return s;
    } catch (e) {
      set({ error: errorMessage(e) });
      throw e;
    }
  },

  disconnect: async () => {
    try {
      const s = await disconnectSubscription();
      set({ status: s, statusMessage: "Subscription disconnected", error: null });
      return s;
    } catch (e) {
      set({ error: errorMessage(e) });
      throw e;
    }
  },
}));
