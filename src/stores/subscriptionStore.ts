import { create } from "zustand";
import {
  cancelSubscriptionDeviceFlow,
  completeSubscriptionManualCode,
  disconnectSubscription,
  getSubscriptionStatus,
  listSubscriptionModels,
  startSubscriptionDeviceFlow,
  type ChatGptSubscriptionModel,
  type ManualCodeExchange,
  type SubscriptionStatus,
} from "../ipc/subscription";

const SUBSCRIPTION_REFRESH_STALE_MS = 30_000;
const DEFAULT_SUBSCRIPTION_PROVIDER = "chatgpt";
let statusRefreshInFlight: Record<string, Promise<SubscriptionStatus | null> | null> = {};
let modelsRefreshInFlight: Record<string, Promise<ChatGptSubscriptionModel[]> | null> = {};

function errorMessage(error: unknown) {
  if (error instanceof Error) return error.message;
  if (typeof error === "object" && error && "message" in error) return String((error as { message?: unknown }).message);
  return "Subscription command failed.";
}

interface SubscriptionStore {
  status: SubscriptionStatus | null;
  models: ChatGptSubscriptionModel[];
  statusesByProvider: Record<string, SubscriptionStatus | null>;
  modelsByProvider: Record<string, ChatGptSubscriptionModel[]>;
  statusHydrated: boolean;
  modelsHydrated: boolean;
  statusHydratedByProvider: Record<string, boolean>;
  modelsHydratedByProvider: Record<string, boolean>;
  statusLastRefreshAt: number;
  modelsLastRefreshAt: number;
  statusLastRefreshAtByProvider: Record<string, number>;
  modelsLastRefreshAtByProvider: Record<string, number>;
  isStatusLoading: boolean;
  isModelsLoading: boolean;
  isStatusRefreshing: boolean;
  isModelsRefreshing: boolean;
  statusMessage: string | null;
  error: string | null;
  refresh: (options?: { force?: boolean; providerId?: string }) => Promise<SubscriptionStatus | null>;
  refreshModels: (options?: { force?: boolean; providerId?: string }) => Promise<ChatGptSubscriptionModel[]>;
  startDeviceFlow: (providerId?: string) => Promise<SubscriptionStatus>;
  cancelDeviceFlow: (providerId?: string) => Promise<SubscriptionStatus>;
  completeManualCode: (providerId: string | undefined, code: string, manualExchange?: ManualCodeExchange | null) => Promise<SubscriptionStatus>;
  disconnect: (providerId?: string) => Promise<SubscriptionStatus>;
}

// Every Frontier provider card used to instantiate its own useSubscription hook,
// so opening the Frontier tab fired six concurrent subscription_get_status /
// subscription_list_models calls — each a synchronous keyring + file read on the
// UI thread. Backing the hook with a single shared store collapses that to one.
export const useSubscriptionStore = create<SubscriptionStore>((set, get) => ({
  status: null,
  models: [],
  statusesByProvider: {},
  modelsByProvider: {},
  statusHydrated: false,
  modelsHydrated: false,
  statusHydratedByProvider: {},
  modelsHydratedByProvider: {},
  statusLastRefreshAt: 0,
  modelsLastRefreshAt: 0,
  statusLastRefreshAtByProvider: {},
  modelsLastRefreshAtByProvider: {},
  isStatusLoading: false,
  isModelsLoading: false,
  isStatusRefreshing: false,
  isModelsRefreshing: false,
  statusMessage: null,
  error: null,

  refresh: async (options) => {
    const providerId = options?.providerId ?? DEFAULT_SUBSCRIPTION_PROVIDER;
    const current = get();
    const now = Date.now();
    const currentStatus = current.statusesByProvider[providerId] ?? (providerId === DEFAULT_SUBSCRIPTION_PROVIDER ? current.status : null);
    const hydrated = current.statusHydratedByProvider[providerId] ?? (providerId === DEFAULT_SUBSCRIPTION_PROVIDER ? current.statusHydrated : false);
    const lastRefreshAt = current.statusLastRefreshAtByProvider[providerId] ?? (providerId === DEFAULT_SUBSCRIPTION_PROVIDER ? current.statusLastRefreshAt : 0);
    if (!options?.force && currentStatus && hydrated && now - lastRefreshAt < SUBSCRIPTION_REFRESH_STALE_MS) {
      return currentStatus;
    }

    if (statusRefreshInFlight[providerId]) return statusRefreshInFlight[providerId];

    statusRefreshInFlight[providerId] = (async () => {
      const hasCachedStatus = Boolean(get().statusesByProvider[providerId] ?? (providerId === DEFAULT_SUBSCRIPTION_PROVIDER ? get().status : null));
      set({ isStatusLoading: !hasCachedStatus, isStatusRefreshing: hasCachedStatus, error: null });
      try {
        const s = await getSubscriptionStatus(providerId);
        set({
          status: providerId === DEFAULT_SUBSCRIPTION_PROVIDER ? s : get().status,
          statusesByProvider: { ...get().statusesByProvider, [providerId]: s },
          statusHydrated: providerId === DEFAULT_SUBSCRIPTION_PROVIDER ? true : get().statusHydrated,
          statusHydratedByProvider: { ...get().statusHydratedByProvider, [providerId]: true },
          statusLastRefreshAt: providerId === DEFAULT_SUBSCRIPTION_PROVIDER ? Date.now() : get().statusLastRefreshAt,
          statusLastRefreshAtByProvider: { ...get().statusLastRefreshAtByProvider, [providerId]: Date.now() },
          isStatusLoading: false,
          isStatusRefreshing: false,
          error: null,
        });
        return s;
      } catch {
        set({ isStatusLoading: false, isStatusRefreshing: false });
        return get().status;
      } finally {
        statusRefreshInFlight[providerId] = null;
      }
    })();

    return statusRefreshInFlight[providerId];
  },

  refreshModels: async (options) => {
    const providerId = options?.providerId ?? DEFAULT_SUBSCRIPTION_PROVIDER;
    const current = get();
    const now = Date.now();
    const currentModels = current.modelsByProvider[providerId] ?? (providerId === DEFAULT_SUBSCRIPTION_PROVIDER ? current.models : []);
    const hydrated = current.modelsHydratedByProvider[providerId] ?? (providerId === DEFAULT_SUBSCRIPTION_PROVIDER ? current.modelsHydrated : false);
    const lastRefreshAt = current.modelsLastRefreshAtByProvider[providerId] ?? (providerId === DEFAULT_SUBSCRIPTION_PROVIDER ? current.modelsLastRefreshAt : 0);
    if (!options?.force && hydrated && now - lastRefreshAt < SUBSCRIPTION_REFRESH_STALE_MS) {
      return currentModels;
    }

    if (modelsRefreshInFlight[providerId]) return modelsRefreshInFlight[providerId];

    modelsRefreshInFlight[providerId] = (async () => {
      const hasCachedModels = Boolean(get().modelsHydratedByProvider[providerId] ?? (providerId === DEFAULT_SUBSCRIPTION_PROVIDER ? get().modelsHydrated : false));
      set({ isModelsLoading: !hasCachedModels, isModelsRefreshing: hasCachedModels, error: null });
      try {
        const m = await listSubscriptionModels(providerId);
        set({
          models: providerId === DEFAULT_SUBSCRIPTION_PROVIDER ? m : get().models,
          modelsByProvider: { ...get().modelsByProvider, [providerId]: m },
          modelsHydrated: providerId === DEFAULT_SUBSCRIPTION_PROVIDER ? true : get().modelsHydrated,
          modelsHydratedByProvider: { ...get().modelsHydratedByProvider, [providerId]: true },
          modelsLastRefreshAt: providerId === DEFAULT_SUBSCRIPTION_PROVIDER ? Date.now() : get().modelsLastRefreshAt,
          modelsLastRefreshAtByProvider: { ...get().modelsLastRefreshAtByProvider, [providerId]: Date.now() },
          isModelsLoading: false,
          isModelsRefreshing: false,
          error: null,
        });
        return m;
      } catch {
        set({ isModelsLoading: false, isModelsRefreshing: false });
        return get().models;
      } finally {
        modelsRefreshInFlight[providerId] = null;
      }
    })();

    return modelsRefreshInFlight[providerId];
  },

  startDeviceFlow: async (providerId = DEFAULT_SUBSCRIPTION_PROVIDER) => {
    try {
      const s = await startSubscriptionDeviceFlow(providerId);
      set({
        status: providerId === DEFAULT_SUBSCRIPTION_PROVIDER ? s : get().status,
        statusesByProvider: { ...get().statusesByProvider, [providerId]: s },
        statusMessage: s.pendingAuth ? "Device flow pending" : "Subscription updated",
        error: null,
      });
      void get().refreshModels({ force: true, providerId });
      return s;
    } catch (e) {
      set({ error: errorMessage(e) });
      throw e;
    }
  },

  cancelDeviceFlow: async (providerId = DEFAULT_SUBSCRIPTION_PROVIDER) => {
    try {
      const s = await cancelSubscriptionDeviceFlow(providerId);
      set({
        status: providerId === DEFAULT_SUBSCRIPTION_PROVIDER ? s : get().status,
        statusesByProvider: { ...get().statusesByProvider, [providerId]: s },
        statusMessage: "Device flow canceled",
        error: null,
      });
      return s;
    } catch (e) {
      set({ error: errorMessage(e) });
      throw e;
    }
  },

  completeManualCode: async (providerId = DEFAULT_SUBSCRIPTION_PROVIDER, code: string, manualExchange?: ManualCodeExchange | null) => {
    try {
      const s = await completeSubscriptionManualCode(providerId, code, manualExchange);
      set({
        status: providerId === DEFAULT_SUBSCRIPTION_PROVIDER ? s : get().status,
        statusesByProvider: { ...get().statusesByProvider, [providerId]: s },
        statusMessage: "Subscription connected",
        error: null,
      });
      void get().refreshModels({ force: true, providerId });
      return s;
    } catch (e) {
      set({ error: errorMessage(e) });
      throw e;
    }
  },

  disconnect: async (providerId = DEFAULT_SUBSCRIPTION_PROVIDER) => {
    try {
      const s = await disconnectSubscription(providerId);
      set({
        status: providerId === DEFAULT_SUBSCRIPTION_PROVIDER ? s : get().status,
        statusesByProvider: { ...get().statusesByProvider, [providerId]: s },
        statusMessage: "Subscription disconnected",
        error: null,
      });
      return s;
    } catch (e) {
      set({ error: errorMessage(e) });
      throw e;
    }
  },
}));
