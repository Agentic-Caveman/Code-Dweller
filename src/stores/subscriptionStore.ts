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

function errorMessage(error: unknown) {
  if (error instanceof Error) return error.message;
  if (typeof error === "object" && error && "message" in error) return String((error as { message?: unknown }).message);
  return "Subscription command failed.";
}

interface SubscriptionStore {
  status: SubscriptionStatus | null;
  models: ChatGptSubscriptionModel[];
  statusMessage: string | null;
  error: string | null;
  refresh: () => Promise<SubscriptionStatus | null>;
  refreshModels: () => Promise<ChatGptSubscriptionModel[]>;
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
  statusMessage: null,
  error: null,

  refresh: async () => {
    try {
      const s = await getSubscriptionStatus();
      set({ status: s, error: null });
      return s;
    } catch {
      return get().status;
    }
  },

  refreshModels: async () => {
    try {
      const m = await listSubscriptionModels();
      set({ models: m, error: null });
      return m;
    } catch {
      return get().models;
    }
  },

  startDeviceFlow: async () => {
    try {
      const s = await startSubscriptionDeviceFlow();
      set({ status: s, statusMessage: s.pendingAuth ? "Device flow pending" : "Subscription updated", error: null });
      void get().refreshModels();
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
