import { create } from "zustand";
import {
  cancelSubscriptionDeviceFlow,
  disconnectSubscription,
  getSubscriptionStatus,
  listSubscriptionModels,
  runSubscriptionProbe,
  startSubscriptionDeviceFlow,
  type ChatGptSubscriptionModel,
  type SubscriptionProbeSummary,
  type SubscriptionStatus,
} from "../ipc/subscription";

interface SubscriptionStore {
  status: SubscriptionStatus | null;
  models: ChatGptSubscriptionModel[];
  statusMessage: string | null;
  error: string | null;
  refresh: () => Promise<SubscriptionStatus>;
  refreshModels: () => Promise<ChatGptSubscriptionModel[]>;
  startDeviceFlow: () => Promise<SubscriptionStatus>;
  cancelDeviceFlow: () => Promise<SubscriptionStatus>;
  disconnect: () => Promise<SubscriptionStatus>;
  runVerificationProbe: () => Promise<SubscriptionProbeSummary>;
}

function errorMessage(error: unknown) {
  if (error instanceof Error) return error.message;
  if (typeof error === "object" && error && "message" in error) return String((error as { message?: unknown }).message);
  return "Subscription command failed.";
}

export const useSubscriptionStore = create<SubscriptionStore>((set, get) => ({
  status: null,
  models: [],
  statusMessage: null,
  error: null,

  refresh: async () => {
    const status = await getSubscriptionStatus();
    set({ status, error: null });
    return status;
  },

  refreshModels: async () => {
    const models = await listSubscriptionModels();
    set({ models, error: null });
    return models;
  },

  startDeviceFlow: async () => {
    try {
      const status = await startSubscriptionDeviceFlow();
      set({ status, statusMessage: status.pendingAuth ? "Device flow pending" : "Subscription updated", error: null });
      void get().refreshModels().catch(() => undefined);
      return status;
    } catch (error) {
      set({ error: errorMessage(error) });
      throw error;
    }
  },

  cancelDeviceFlow: async () => {
    try {
      const status = await cancelSubscriptionDeviceFlow();
      set({ status, statusMessage: "Device flow canceled", error: null });
      return status;
    } catch (error) {
      set({ error: errorMessage(error) });
      throw error;
    }
  },

  disconnect: async () => {
    try {
      const status = await disconnectSubscription();
      set({ status, statusMessage: "Subscription disconnected", error: null });
      return status;
    } catch (error) {
      set({ error: errorMessage(error) });
      throw error;
    }
  },

  runVerificationProbe: async () => runSubscriptionProbe(),
}));
