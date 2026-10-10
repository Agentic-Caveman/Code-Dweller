import { create } from "zustand";
import {
  connectFrontierProvider,
  deleteFrontierCustomProvider,
  disconnectFrontierProvider,
  listFrontierProviders,
  refreshFrontierProviderModels,
  saveFrontierCustomProvider,
  saveFrontierManualModels,
  setFrontierProviderEnabled,
  type CustomFrontierModel,
  type FrontierProviderCard,
  type FrontierProviderRef,
  type FrontierProviderList,
  type SaveCustomProviderRequest,
} from "../ipc/frontier";
import { useSessionUiStore } from "./sessionUiStore";

const FRONTIER_REFRESH_STALE_MS = 30_000;
// Live catalogs (e.g. OpenRouter's model list) are only ever re-fetched from
// the provider's API at connect time or on an explicit "Refresh models"
// click — the config-reread above just replays the cached list. Without a
// background TTL, newly released models (like a fresh OpenRouter listing)
// stay invisible indefinitely. Piggyback a live re-fetch on top of the cheap
// refresh whenever a connected provider's cache looks older than this.
const FRONTIER_MODEL_LIST_STALE_MS = 24 * 60 * 60 * 1000;
let refreshInFlight: Promise<FrontierProviderList> | null = null;

interface FrontierStore {
  state: FrontierProviderList | null;
  providers: FrontierProviderCard[];
  hydrated: boolean;
  lastRefreshAt: number;
  isLoading: boolean;
  isRefreshing: boolean;
  statusMessage: string | null;
  error: string | null;
  refresh: (options?: { force?: boolean }) => Promise<FrontierProviderList>;
  connect: (provider: FrontierProviderRef, apiKey: string) => Promise<FrontierProviderCard>;
  disconnect: (provider: FrontierProviderRef) => Promise<FrontierProviderCard>;
  setEnabled: (provider: FrontierProviderRef, enabled: boolean) => Promise<FrontierProviderCard>;
  refreshModels: (provider: FrontierProviderRef) => Promise<FrontierProviderCard>;
  /** Save a custom provider profile (create when the id is empty). */
  saveCustomProvider: (request: SaveCustomProviderRequest) => Promise<FrontierProviderList>;
  /** Delete a custom provider, its models and its stored credential. */
  deleteCustomProvider: (provider: string) => Promise<FrontierProviderList>;
  /** Replace the manual model rows for a built-in provider (NVIDIA). */
  saveManualModels: (provider: string, models: CustomFrontierModel[]) => Promise<FrontierProviderList>;
}

function applyProviderList(next: FrontierProviderList) {
  useFrontierStore.setState({
    state: next,
    providers: next.providers,
    hydrated: true,
    lastRefreshAt: Date.now(),
    isLoading: false,
    isRefreshing: false,
    error: null,
  });
}

function replaceProvider(providers: FrontierProviderCard[], next: FrontierProviderCard) {
  return providers.map((provider) => (provider.id === next.id ? next : provider));
}

// Silently re-fetch any connected API-key provider whose model cache is
// older than the TTL, or was never stamped at all (pre-existing installs).
// Runs in the background after a normal refresh() resolves so it never
// blocks opening the picker; failures are swallowed since this is best-effort.
const staleModelFetchInFlight = new Set<string>();
function refreshStaleProviderModels(providers: FrontierProviderCard[]) {
  const now = Date.now();
  for (const provider of providers) {
    if (provider.kind !== "api-key" || !provider.connected) continue;
    const fetchedAt = provider.modelsFetchedAt ? Date.parse(provider.modelsFetchedAt) : NaN;
    const isStale = Number.isNaN(fetchedAt) || now - fetchedAt > FRONTIER_MODEL_LIST_STALE_MS;
    if (!isStale || staleModelFetchInFlight.has(provider.id)) continue;
    staleModelFetchInFlight.add(provider.id);
    void refreshFrontierProviderModels(provider.id)
      .then((next) => {
        useFrontierStore.setState((state) => ({ providers: replaceProvider(state.providers, next) }));
      })
      .catch(() => undefined)
      .finally(() => staleModelFetchInFlight.delete(provider.id));
  }
}

function errorMessage(error: unknown) {
  if (error instanceof Error) return error.message;
  if (typeof error === "object" && error && "message" in error) return String((error as { message?: unknown }).message);
  return "Frontier provider command failed.";
}

export const useFrontierStore = create<FrontierStore>((set, get) => ({
  state: null,
  providers: [],
  hydrated: false,
  lastRefreshAt: 0,
  isLoading: false,
  isRefreshing: false,
  statusMessage: null,
  error: null,

  refresh: async (options) => {
    const current = get();
    const now = Date.now();
    if (!options?.force && current.state && current.hydrated && now - current.lastRefreshAt < FRONTIER_REFRESH_STALE_MS) {
      return current.state;
    }

    if (refreshInFlight) return refreshInFlight;

    refreshInFlight = (async () => {
      const hasCachedState = Boolean(get().state);
      set({ isLoading: !hasCachedState, isRefreshing: hasCachedState, error: null });
      try {
        const state = await listFrontierProviders();
        set({
          state,
          providers: state.providers,
          hydrated: true,
          lastRefreshAt: Date.now(),
          isLoading: false,
          isRefreshing: false,
          error: null,
        });
        void refreshStaleProviderModels(state.providers);
        return state;
      } catch (error) {
        set({ isLoading: false, isRefreshing: false, error: errorMessage(error) });
        throw error;
      } finally {
        refreshInFlight = null;
      }
    })();

    return refreshInFlight;
  },

  connect: async (provider, apiKey) => {
    try {
      const next = await connectFrontierProvider({ provider, apiKey });
      set((state) => ({
        providers: replaceProvider(state.providers, next),
        statusMessage: `${next.label} connected`,
        error: null }));
      void useSessionUiStore.getState().triggerHint("frontier_connected", "surface:frontier-connect");
      void get().refresh({ force: true }).catch(() => undefined);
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
        error: null }));
      void get().refresh({ force: true }).catch(() => undefined);
      return next;
    } catch (error) {
      set({ error: errorMessage(error) });
      throw error;
    }
  },

  refreshModels: async (provider) => {
    try {
      const next = await refreshFrontierProviderModels(provider);
      // Patch the returned card directly (same rationale as setEnabled: a full
      // refresh re-reads every provider's keyring state on the UI thread).
      set((state) => ({
        providers: replaceProvider(state.providers, next),
        statusMessage: `${next.label} models refreshed (${next.modelCount})`,
        error: null }));
      return next;
    } catch (error) {
      set({ error: errorMessage(error) });
      throw error;
    }
  },

  setEnabled: async (provider, enabled) => {
    try {
      const next = await setFrontierProviderEnabled(provider, enabled);
      // The command returns the freshly persisted card, so patch it in directly.
      // A full refresh() here re-reads every provider's keyring state on the UI
      // thread and froze the app on each toggle — the optimistic patch is enough.
      set((state) => ({
        providers: replaceProvider(state.providers, next),
        statusMessage: `${next.label} ${enabled ? "enabled" : "disabled"}`,
        error: null }));
      return next;
    } catch (error) {
      set({ error: errorMessage(error) });
      throw error;
    }
  },

  saveCustomProvider: async (request) => {
    try {
      const next = await saveFrontierCustomProvider(request);
      applyProviderList(next);
      return next;
    } catch (error) {
      set({ error: errorMessage(error) });
      throw error;
    }
  },

  deleteCustomProvider: async (provider) => {
    try {
      const next = await deleteFrontierCustomProvider(provider);
      applyProviderList(next);
      return next;
    } catch (error) {
      set({ error: errorMessage(error) });
      throw error;
    }
  },

  saveManualModels: async (provider, models) => {
    try {
      const next = await saveFrontierManualModels(provider, models);
      applyProviderList(next);
      return next;
    } catch (error) {
      set({ error: errorMessage(error) });
      throw error;
    }
  },
}));
