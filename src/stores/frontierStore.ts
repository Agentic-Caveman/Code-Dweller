import { create } from "zustand";
import {
  connectFrontierProvider,
  disconnectFrontierProvider,
  listFrontierProviders,
  runFrontierProviderProbe,
  setFrontierProviderEnabled,
  type FrontierProviderCard,
  type FrontierProviderId,
  type FrontierProviderList,
  type FrontierProviderProbeSummary,
} from "../ipc/frontier";
import { useSessionUiStore } from "./sessionUiStore";

interface FrontierStore {
  state: FrontierProviderList | null;
  providers: FrontierProviderCard[];
  statusMessage: string | null;
  error: string | null;
  refresh: () => Promise<FrontierProviderList>;
  connect: (provider: FrontierProviderId, apiKey: string) => Promise<FrontierProviderCard>;
  disconnect: (provider: FrontierProviderId) => Promise<FrontierProviderCard>;
  setEnabled: (provider: FrontierProviderId, enabled: boolean) => Promise<FrontierProviderCard>;
  runVerificationProbe: () => Promise<FrontierProviderProbeSummary>;
}

function replaceProvider(providers: FrontierProviderCard[], next: FrontierProviderCard) {
  return providers.map((provider) => (provider.id === next.id ? next : provider));
}

function errorMessage(error: unknown) {
  if (error instanceof Error) return error.message;
  if (typeof error === "object" && error && "message" in error) return String((error as { message?: unknown }).message);
  return "Frontier provider command failed.";
}

export const useFrontierStore = create<FrontierStore>((set, get) => ({
  state: null,
  providers: [],
  statusMessage: null,
  error: null,

  refresh: async () => {
    const state = await listFrontierProviders();
    set({ state, providers: state.providers, error: null });
    return state;
  },

  connect: async (provider, apiKey) => {
    try {
      const next = await connectFrontierProvider({ provider, apiKey });
      set((state) => ({
        providers: replaceProvider(state.providers, next),
        statusMessage: `${next.label} connected`,
        error: null,
      }));
      void useSessionUiStore.getState().triggerHint("frontier_connected", "surface:frontier-connect");
      void get().refresh().catch(() => undefined);
      return next;
    } catch (error) {
      set({ error: errorMessage(error) });
      throw error;
    }
  },

  disconnect: async (provider) => {
    try {
      const next = await disconnectFrontierProvider(provider);
      set((state) => ({
        providers: replaceProvider(state.providers, next),
        statusMessage: `${next.label} disconnected`,
        error: null,
      }));
      void get().refresh().catch(() => undefined);
      return next;
    } catch (error) {
      set({ error: errorMessage(error) });
      throw error;
    }
  },

  setEnabled: async (provider, enabled) => {
    try {
      const next = await setFrontierProviderEnabled(provider, enabled);
      set((state) => ({
        providers: replaceProvider(state.providers, next),
        statusMessage: `${next.label} ${enabled ? "enabled" : "disabled"}`,
        error: null,
      }));
      void get().refresh().catch(() => undefined);
      return next;
    } catch (error) {
      set({ error: errorMessage(error) });
      throw error;
    }
  },

  runVerificationProbe: async () => runFrontierProviderProbe(),
}));
