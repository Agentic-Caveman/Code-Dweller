import { create } from "zustand";
import { listenExecutionEvents } from "../ipc/executionStream";
import {
  REASONING_CAPABILITY_SCHEMA_VERSION,
  freshCachedCapability,
} from "../lib/reasoningEfforts";
import {
  cancelSubscriptionDeviceFlow,
  completeSubscriptionManualCode,
  disconnectSubscription,
  getSubscriptionStatus,
  listSubscriptionModels,
  startSubscriptionDeviceFlow,
  type SubscriptionModel,
  type ManualCodeExchange,
  type SubscriptionStatus,
} from "../ipc/subscription";

const SUBSCRIPTION_REFRESH_STALE_MS = 30_000;
const DEFAULT_SUBSCRIPTION_PROVIDER = "chatgpt";
const CLAUDE_SUBSCRIPTION_PROVIDER = "claude-subscription";
const CLAUDE_STATUS_POLL_MS = 1_000;
const CLAUDE_STATUS_POLL_TIMEOUT_MS = 15 * 60_000;
let statusRefreshInFlight: Record<string, Promise<SubscriptionStatus | null> | null> = {};
let modelsRefreshInFlight: Record<string, Promise<SubscriptionModel[]> | null> = {};
let modelsRefreshInFlightForced: Record<string, boolean> = {};
let queuedForcedModelsRefresh: Record<string, Promise<SubscriptionModel[]> | null> = {};
let claudeStatusPollTimer: ReturnType<typeof setTimeout> | null = null;
let claudeStatusPollDeadline = 0;
const statusRevisions: Record<string, number> = {};

// The catalog a provider last returned, kept across restarts. A subscription
// list is a network round trip behind a token refresh, so at boot the app has
// favourites long before it has models -- and answering "I don't know yet"
// with a blank list makes a model the user picked yesterday look deleted. The
// last known list is the honest thing to show while the live one is fetched;
// the fetch overwrites it the moment it lands.
const MODELS_STORAGE_KEY = "cd_subscription_models";
const CONNECTIONS_STORAGE_KEY = "cd_subscription_connections";

function loadPersistedConnections(): Record<string, boolean> {
  try {
    const parsed: unknown = JSON.parse(localStorage.getItem(CONNECTIONS_STORAGE_KEY) ?? "{}");
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
    return Object.fromEntries(Object.entries(parsed).filter(([, value]) => typeof value === "boolean"));
  } catch {
    return {};
  }
}

/** Persisted catalog envelope: the rows, plus the §2 capability-cache schema
 * they were written under. Hydration compares `capabilityCacheVersion` to
 * REASONING_CAPABILITY_SCHEMA_VERSION so a cache written under any other
 * capability schema is never shown as current. */
interface PersistedModelsEnvelope {
  capabilityCacheVersion: number;
  providers: Record<string, SubscriptionModel[]>;
}

/** A cached row keeps its list identity; its reasoning metadata is dropped
 * unless the cache was written under the current §2 capability schema AND
 * the row's own capability cacheVersion is current. Stale metadata reads as
 * "capabilities unknown" — never as a current set of options. */
function hydrateCachedModel(model: SubscriptionModel, schemaCurrent: boolean): SubscriptionModel {
  const capability = model.reasoningCapability ?? model.reasoning_capability ?? null;
  if (!schemaCurrent) {
    const rest = { ...model } as Record<string, unknown>;
    delete rest.reasoningCapability;
    delete rest.reasoning_capability;
    delete rest.supported_reasoning_efforts;
    delete rest.default_reasoning_effort;
    return rest as unknown as SubscriptionModel;
  }
  if (capability == null) return model;
  const fresh = freshCachedCapability(capability);
  if (fresh) return { ...model, reasoningCapability: fresh };
  const rest = { ...model } as Record<string, unknown>;
  delete rest.reasoningCapability;
  delete rest.reasoning_capability;
  delete rest.supported_reasoning_efforts;
  delete rest.default_reasoning_effort;
  return rest as unknown as SubscriptionModel;
}

function loadPersistedModels(): Record<string, SubscriptionModel[]> {
  try {
    const raw = localStorage.getItem(MODELS_STORAGE_KEY);
    if (!raw) return {};
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
    const envelope = parsed as Record<string, unknown>;
    const schemaCurrent =
      typeof envelope.capabilityCacheVersion === "number" &&
      envelope.capabilityCacheVersion === REASONING_CAPABILITY_SCHEMA_VERSION;
    const wrapped = envelope.providers;
    const providers: Record<string, unknown> | null =
      wrapped && typeof wrapped === "object" && !Array.isArray(wrapped)
        ? (wrapped as Record<string, unknown>)
        : // A bare provider->rows map (or a foreign envelope) is a cache
          // written before this capability schema: the rows are still the
          // honest list, but nothing reasoning-shaped inside may survive.
          Object.keys(envelope).length > 0 && Object.values(envelope).every((value) => Array.isArray(value))
          ? envelope
          : null;
    if (!providers) return {};
    return Object.fromEntries(
      Object.entries(providers)
        .filter(([, models]) => Array.isArray(models) && models.length > 0)
        .map(([providerId, models]) => [
          providerId,
          (models as SubscriptionModel[]).map((model) => hydrateCachedModel(model, schemaCurrent)),
        ]),
    );
  } catch {
    return {};
  }
}

function persistModels(modelsByProvider: Record<string, SubscriptionModel[]>) {
  try {
    const envelope: PersistedModelsEnvelope = {
      capabilityCacheVersion: REASONING_CAPABILITY_SCHEMA_VERSION,
      providers: modelsByProvider,
    };
    localStorage.setItem(MODELS_STORAGE_KEY, JSON.stringify(envelope));
  } catch {
    // A catalog cache is not worth failing a refresh over.
  }
}

function errorMessage(error: unknown) {
  if (error instanceof Error) return error.message;
  if (typeof error === "object" && error && "message" in error) return String((error as { message?: unknown }).message);
  return "Subscription command failed.";
}

interface SubscriptionStore {
  status: SubscriptionStatus | null;
  models: SubscriptionModel[];
  statusesByProvider: Record<string, SubscriptionStatus | null>;
  modelsByProvider: Record<string, SubscriptionModel[]>;
  rememberedConnectionsByProvider: Record<string, boolean>;
  applyStatus: (status: SubscriptionStatus) => void;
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
  refreshModels: (options?: { force?: boolean; providerId?: string }) => Promise<SubscriptionModel[]>;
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
  // Seeded from the last known catalog, so the first paint of the picker shows
  // the models the user actually has rather than an empty list that reads as
  // "these are gone". `modelsHydrated*` stays false: this is remembered, not
  // confirmed, and a favourite still resolves against it either way.
  models: loadPersistedModels()[DEFAULT_SUBSCRIPTION_PROVIDER] ?? [],
  statusesByProvider: {},
  modelsByProvider: loadPersistedModels(),
  rememberedConnectionsByProvider: loadPersistedConnections(),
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

  applyStatus: (s) => {
    const providerId = s.providerId;
    statusRevisions[providerId] = (statusRevisions[providerId] ?? 0) + 1;
    const rememberedConnectionsByProvider = {
      ...get().rememberedConnectionsByProvider,
      [providerId]: s.connected && !s.needsReauth,
    };
    // Persist only the connection flag. Status can contain pending OAuth
    // exchange details, which must never be copied to localStorage.
    try {
      localStorage.setItem(CONNECTIONS_STORAGE_KEY, JSON.stringify(rememberedConnectionsByProvider));
    } catch { /* A cache failure must not prevent a live status update. */ }
    set({
      status: providerId === DEFAULT_SUBSCRIPTION_PROVIDER ? s : get().status,
      statusesByProvider: { ...get().statusesByProvider, [providerId]: s },
      rememberedConnectionsByProvider,
      statusHydrated: providerId === DEFAULT_SUBSCRIPTION_PROVIDER ? true : get().statusHydrated,
      statusHydratedByProvider: { ...get().statusHydratedByProvider, [providerId]: true },
      statusLastRefreshAt: providerId === DEFAULT_SUBSCRIPTION_PROVIDER ? Date.now() : get().statusLastRefreshAt,
      statusLastRefreshAtByProvider: { ...get().statusLastRefreshAtByProvider, [providerId]: Date.now() },
    });
  },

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
      const revision = statusRevisions[providerId] ?? 0;
      try {
        const s = await getSubscriptionStatus(providerId);
        // A status event or sign-out that arrived during this request is newer
        // than its snapshot; a late response must not undo it.
        if ((statusRevisions[providerId] ?? 0) === revision) get().applyStatus(s);
        set({
          isStatusLoading: false,
          isStatusRefreshing: false,
          error: null,
        });
        return get().statusesByProvider[providerId] ?? s;
      } catch {
        set({ isStatusLoading: false, isStatusRefreshing: false });
        return get().statusesByProvider[providerId]
          ?? (providerId === DEFAULT_SUBSCRIPTION_PROVIDER ? get().status : null);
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

    if (modelsRefreshInFlight[providerId]) {
      // A manual refresh must not silently piggyback on a non-forced boot
      // request. Wait for it to complete, then make one forced request.
      if (options?.force && !modelsRefreshInFlightForced[providerId]) {
        if (!queuedForcedModelsRefresh[providerId]) {
          const ongoing = modelsRefreshInFlight[providerId]!;
          const forced = ongoing.catch(() => []).then(() =>
            get().refreshModels({ providerId, force: true }));
          queuedForcedModelsRefresh[providerId] = forced;
          void forced.finally(() => {
            if (queuedForcedModelsRefresh[providerId] === forced) {
              queuedForcedModelsRefresh[providerId] = null;
            }
          }).catch(() => undefined);
        }
        return queuedForcedModelsRefresh[providerId]!;
      }
      return queuedForcedModelsRefresh[providerId] ?? modelsRefreshInFlight[providerId]!;
    }

    modelsRefreshInFlightForced[providerId] = options?.force === true;
    modelsRefreshInFlight[providerId] = (async () => {
      const hasCachedModels = currentModels.length > 0 || Boolean(get().modelsHydratedByProvider[providerId]);
      set({ isModelsLoading: !hasCachedModels, isModelsRefreshing: hasCachedModels, error: null });
      try {
        const m = await listSubscriptionModels(providerId, options?.force ?? false);
        const nextModelsByProvider = { ...get().modelsByProvider, [providerId]: m };
        persistModels(nextModelsByProvider);
        set({
          models: providerId === DEFAULT_SUBSCRIPTION_PROVIDER ? m : get().models,
          modelsByProvider: nextModelsByProvider,
          modelsHydrated: providerId === DEFAULT_SUBSCRIPTION_PROVIDER ? true : get().modelsHydrated,
          modelsHydratedByProvider: { ...get().modelsHydratedByProvider, [providerId]: true },
          modelsLastRefreshAt: providerId === DEFAULT_SUBSCRIPTION_PROVIDER ? Date.now() : get().modelsLastRefreshAt,
          modelsLastRefreshAtByProvider: { ...get().modelsLastRefreshAtByProvider, [providerId]: Date.now() },
          isModelsLoading: false,
          isModelsRefreshing: false,
          error: null,
        });
        return m;
      } catch (error) {
        set({ isModelsLoading: false, isModelsRefreshing: false, error: errorMessage(error) });
        // Keep last-known rows visible, but callers must see that discovery failed.
        throw error;
      } finally {
        modelsRefreshInFlight[providerId] = null;
        modelsRefreshInFlightForced[providerId] = false;
      }
    })();

    return modelsRefreshInFlight[providerId];
  },

  startDeviceFlow: async (providerId = DEFAULT_SUBSCRIPTION_PROVIDER) => {
    try {
      const s = await startSubscriptionDeviceFlow(providerId);
      get().applyStatus(s);
      set({
        statusMessage: s.pendingAuth ? "Device flow pending" : "Subscription updated",
        error: null,
      });
      // Every provider can have a rotating refresh token. Fetching models
      // while a replacement sign-in is pending races the OLD credential and
      // can revoke the pending device code when the old token is rejected.
      // Wait for successful authorization to finish before asking for models.
      if (!s.pendingAuth && s.connected && !s.needsReauth) {
        void get().refreshModels({ force: true, providerId }).catch(() => undefined);
      }
      if (providerId === CLAUDE_SUBSCRIPTION_PROVIDER && s.pendingAuth) {
        startClaudeStatusPolling();
      }
      return s;
    } catch (e) {
      set({ error: errorMessage(e) });
      throw e;
    }
  },

  cancelDeviceFlow: async (providerId = DEFAULT_SUBSCRIPTION_PROVIDER) => {
    try {
      if (providerId === CLAUDE_SUBSCRIPTION_PROVIDER) stopClaudeStatusPolling();
      const s = await cancelSubscriptionDeviceFlow(providerId);
      get().applyStatus(s);
      const isBrowserPkce = providerId === "xai" || providerId === "claude-subscription";
      set({
        statusMessage: isBrowserPkce ? "Authorization canceled" : "Device flow canceled",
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
      get().applyStatus(s);
      if (providerId === CLAUDE_SUBSCRIPTION_PROVIDER) stopClaudeStatusPolling();
      set({
        statusMessage: "Subscription connected",
        error: null,
      });
      void get().refreshModels({ force: true, providerId }).catch(() => undefined);
      return s;
    } catch (e) {
      set({ error: errorMessage(e) });
      throw e;
    }
  },

  disconnect: async (providerId = DEFAULT_SUBSCRIPTION_PROVIDER) => {
    try {
      if (providerId === CLAUDE_SUBSCRIPTION_PROVIDER) stopClaudeStatusPolling();
      const s = await disconnectSubscription(providerId);
      get().applyStatus(s);
      // Deliberately signing out is the one case where the remembered catalog
      // is wrong to keep: there is no account behind it any more.
      const nextModelsByProvider = { ...get().modelsByProvider, [providerId]: [] };
      persistModels(nextModelsByProvider);
      set({
        models: providerId === DEFAULT_SUBSCRIPTION_PROVIDER ? [] : get().models,
        modelsByProvider: nextModelsByProvider,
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

let statusSubscription: Promise<() => void> | null = null;

export function ensureSubscriptionStatusSubscription(): Promise<() => void> {
  if (!(globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__) {
    return Promise.resolve(() => undefined);
  }
  if (statusSubscription) return statusSubscription;
  statusSubscription = listenExecutionEvents((event) => {
    if (event.type !== "subscriptionStatusChanged"
      || typeof event.providerId !== "string"
      || typeof event.connected !== "boolean") return;
    const store = useSubscriptionStore.getState();
    const previous = store.statusesByProvider[event.providerId];
    const next = event as unknown as SubscriptionStatus;
    store.applyStatus(next);
    // Device authorization completed: now, and only now, it is safe to
    // discover models using the freshly rotated credentials.
    if (next.connected && !next.pendingAuth && !next.needsReauth
      && previous?.pendingAuth && !previous.connected) {
      void useSubscriptionStore.getState().refreshModels({
        force: true,
        providerId: event.providerId,
      }).catch(() => undefined);
    }
  }).then((unlisten) => {
    let disposed = false;
    return () => {
      if (disposed) return;
      disposed = true;
      unlisten();
      statusSubscription = null;
    };
  }).catch((error) => {
    statusSubscription = null;
    console.error("[subscription] status listener failed", error);
    return () => undefined;
  });
  return statusSubscription;
}

function stopClaudeStatusPolling() {
  if (claudeStatusPollTimer !== null) {
    clearTimeout(claudeStatusPollTimer);
    claudeStatusPollTimer = null;
  }
  claudeStatusPollDeadline = 0;
}

function startClaudeStatusPolling() {
  stopClaudeStatusPolling();
  claudeStatusPollDeadline = Date.now() + CLAUDE_STATUS_POLL_TIMEOUT_MS;

  const poll = async () => {
    const store = useSubscriptionStore.getState();
    const status = await store.refresh({
      force: true,
      providerId: CLAUDE_SUBSCRIPTION_PROVIDER,
    });
    if (!status?.pendingAuth) {
      stopClaudeStatusPolling();
      useSubscriptionStore.setState({
        statusMessage: status?.connected
          ? "Subscription connected"
          : status?.lastError ?? "Authorization ended",
      });
      if (status?.connected) {
        void useSubscriptionStore.getState().refreshModels({
          force: true,
          providerId: CLAUDE_SUBSCRIPTION_PROVIDER,
        }).catch(() => undefined);
      }
      return;
    }
    if (Date.now() >= claudeStatusPollDeadline) {
      stopClaudeStatusPolling();
      return;
    }
    claudeStatusPollTimer = setTimeout(poll, CLAUDE_STATUS_POLL_MS);
  };

  claudeStatusPollTimer = setTimeout(poll, CLAUDE_STATUS_POLL_MS);
}
