import { create } from "zustand";
import {
  messagingAssignTask,
  messagingCheckTaskStatus,
  messagingConnectBridge,
  messagingDisconnectBridge,
  messagingUnbindSession,
  messagingGetState,
  messagingReceiveMessage,
  messagingRespondPairing,
  messagingReviewTask,
  messagingSetConversationalVoice,
  messagingSetDmPolicy,
  MESSAGING_UPDATED_EVENT,
  messagingSendMessage,
  messagingSendProactiveNotification,
  messagingUpdateAllowlist,
  type MessagingBridgeCard,
  type MessagingBridgeId,
  type MessagingMessageResult,
  type MessagingReviewDecision,
  type MessagingSendResult,
  type MessagingState,
  type MessagingTaskResult,
} from "../ipc/messaging";
import { listen } from "@tauri-apps/api/event";

const MESSAGING_REFRESH_STALE_MS = 30_000;
let refreshInFlight: Promise<MessagingState> | null = null;
let updateListenerBound = false;
// Never let a poll begun before a local unbind resurrect its old session tag.
let bindingChangeEpoch = 0;

/** Sidecar events (QR rotation, connect, inbound) push state changes from
 * Rust; refresh the store whenever one lands. */
function bindUpdateListener(refresh: () => Promise<unknown>) {
  if (updateListenerBound) return;
  updateListenerBound = true;
  if (!(globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__) return;
  void listen(MESSAGING_UPDATED_EVENT, () => void refresh().catch(() => undefined))
    .catch(() => {
      updateListenerBound = false;
    });
}

interface MessagingStore {
  state: MessagingState | null;
  bridges: MessagingBridgeCard[];
  hydrated: boolean;
  lastRefreshAt: number;
  isLoading: boolean;
  isRefreshing: boolean;
  lastMessage: MessagingMessageResult | null;
  lastSend: MessagingSendResult | null;
  lastTask: MessagingTaskResult | null;
  statusMessage: string | null;
  error: string | null;
  refresh: (options?: { force?: boolean }) => Promise<MessagingState>;
  connect: (bridge: MessagingBridgeId, token?: string, account?: string) => Promise<MessagingBridgeCard>;
  disconnect: (bridge: MessagingBridgeId) => Promise<MessagingBridgeCard>;
  unbindSession: (bridge: MessagingBridgeId, sessionId: string) => Promise<void>;
  addAllowlistAccount: (bridge: MessagingBridgeId, account: string, name?: string) => Promise<MessagingBridgeCard>;
  removeAllowlistAccount: (bridge: MessagingBridgeId, account: string) => Promise<MessagingBridgeCard>;
  setAllowlistName: (bridge: MessagingBridgeId, account: string, name: string) => Promise<MessagingBridgeCard>;
  setDmPolicy: (bridge: MessagingBridgeId, policy: "allowlist" | "pairing") => Promise<MessagingBridgeCard>;
  respondPairing: (bridge: MessagingBridgeId, code: string, approve: boolean) => Promise<MessagingBridgeCard>;
  setConversationalVoice: (enabled: boolean) => Promise<void>;
  receiveMessage: (bridge: MessagingBridgeId, account: string, text: string, voiceNote?: boolean, attachmentKind?: string) => Promise<MessagingMessageResult>;
  sendMessage: (bridge: MessagingBridgeId, text: string, voiceNote?: boolean) => Promise<MessagingSendResult>;
  assignTask: (bridge: MessagingBridgeId, account: string, description: string) => Promise<MessagingTaskResult>;
  checkTaskStatus: (bridge: MessagingBridgeId, account: string, runId: string) => Promise<MessagingTaskResult>;
  reviewTask: (bridge: MessagingBridgeId, account: string, runId: string, decision: MessagingReviewDecision, reason?: string) => Promise<MessagingTaskResult>;
  sendProactive: (text: string) => Promise<void>;
}

function replaceBridge(bridges: MessagingBridgeCard[], next: MessagingBridgeCard) {
  return bridges.map((bridge) => (bridge.id === next.id ? next : bridge));
}

function errorMessage(error: unknown) {
  if (error instanceof Error) return error.message;
  if (typeof error === "object" && error && "message" in error) return String((error as { message?: unknown }).message);
  return "Messaging bridge command failed.";
}

export const useMessagingStore = create<MessagingStore>((set, get) => ({
  state: null,
  bridges: [],
  hydrated: false,
  lastRefreshAt: 0,
  isLoading: false,
  isRefreshing: false,
  lastMessage: null,
  lastSend: null,
  lastTask: null,
  statusMessage: null,
  error: null,

  refresh: async (options) => {
    bindUpdateListener(() => get().refresh({ force: true }));
    const current = get();
    const now = Date.now();
    if (!options?.force && current.state && current.hydrated && now - current.lastRefreshAt < MESSAGING_REFRESH_STALE_MS) {
      return current.state;
    }

    if (refreshInFlight) return refreshInFlight;

    refreshInFlight = (async () => {
      const hasCachedState = Boolean(get().state);
      const observedBindingEpoch = bindingChangeEpoch;
      set({ isLoading: !hasCachedState, isRefreshing: hasCachedState, error: null });
      try {
        const received = await messagingGetState();
        const state = observedBindingEpoch === bindingChangeEpoch ? received : {
          ...received,
          sessionBindings: get().state?.sessionBindings ?? received.sessionBindings,
        };
        set({
          state,
          bridges: state.bridges,
          hydrated: true,
          lastRefreshAt: Date.now(),
          isLoading: false,
          isRefreshing: false,
          error: null,
        });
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

  connect: async (bridge, token, account) => {
    try {
      const next = await messagingConnectBridge({ bridge, token, account });
      set((state) => ({
        bridges: replaceBridge(state.bridges, next),
        statusMessage: next.connected ? `${next.label} connected` : null,
        error: null }));
      void get().refresh({ force: true }).catch(() => undefined);
      return next;
    } catch (error) {
      set({ error: errorMessage(error) });
      throw error;
    }
  },

  disconnect: async (bridge) => {
    try {
      const next = await messagingDisconnectBridge(bridge);
      set((state) => ({
        bridges: replaceBridge(state.bridges, next),
        statusMessage: `${next.label} disconnected`,
        error: null }));
      void get().refresh({ force: true }).catch(() => undefined);
      return next;
    } catch (error) {
      set({ error: errorMessage(error) });
      throw error;
    }
  },

  unbindSession: async (bridge, sessionId) => {
    try {
      const bindings = await messagingUnbindSession(bridge, sessionId);
      bindingChangeEpoch += 1;
      set((current) => ({
        state: current.state ? { ...current.state, sessionBindings: bindings } : current.state,
        statusMessage: bridge + " disconnected from this session; the bridge account remains connected",
        error: null,
      }));
      // The response is authoritative for bindings. Refresh the rest of the
      // account/bridge state independently; no credentials are touched.
      void get().refresh({ force: true }).catch(() => undefined);
    } catch (error) {
      set({ error: errorMessage(error) });
      throw error;
    }
  },

  addAllowlistAccount: async (bridge, account, name = "") => {
    const trimmed = account.trim();
    const current = get().bridges.find((candidate) => candidate.id === bridge);
    const accounts = [...(current?.allowlist ?? [])];
    if (trimmed.length > 0 && !accounts.includes(trimmed)) accounts.push(trimmed);
    const names = { ...current?.allowlistNames };
    if (name.trim()) names[trimmed] = name.trim();
    try {
      const next = await messagingUpdateAllowlist({ bridge, accounts, names });
      set((state) => ({
        bridges: replaceBridge(state.bridges, next),
        statusMessage: `${next.label} allowlist updated`,
        error: null }));
      void get().refresh({ force: true }).catch(() => undefined);
      return next;
    } catch (error) {
      set({ error: errorMessage(error) });
      throw error;
    }
  },

  removeAllowlistAccount: async (bridge, account) => {
    const current = get().bridges.find((candidate) => candidate.id === bridge);
    const accounts = (current?.allowlist ?? []).filter((value) => value !== account);
    const names = { ...current?.allowlistNames };
    delete names[account];
    try {
      const next = await messagingUpdateAllowlist({ bridge, accounts, names });
      set((state) => ({
        bridges: replaceBridge(state.bridges, next),
        statusMessage: `${next.label} allowlist updated`,
        error: null }));
      void get().refresh({ force: true }).catch(() => undefined);
      return next;
    } catch (error) {
      set({ error: errorMessage(error) });
      throw error;
    }
  },

  setAllowlistName: async (bridge, account, name) => {
    const current = get().bridges.find((candidate) => candidate.id === bridge);
    if (!current?.allowlist.includes(account)) throw new Error("Sender is no longer authorized");
    const names = { ...current.allowlistNames };
    if (name.trim()) names[account] = name.trim();
    else delete names[account];
    try {
      const next = await messagingUpdateAllowlist({ bridge, accounts: current.allowlist, names });
      set((state) => ({ bridges: replaceBridge(state.bridges, next), statusMessage: `${next.label} sender name updated`, error: null }));
      void get().refresh({ force: true }).catch(() => undefined);
      return next;
    } catch (error) {
      set({ error: errorMessage(error) });
      throw error;
    }
  },

  setDmPolicy: async (bridge, policy) => {
    try {
      const next = await messagingSetDmPolicy(bridge, policy);
      set((state) => ({
        bridges: replaceBridge(state.bridges, next),
        statusMessage: `${next.label} DM policy: ${policy}`,
        error: null }));
      void get().refresh({ force: true }).catch(() => undefined);
      return next;
    } catch (error) {
      set({ error: errorMessage(error) });
      throw error;
    }
  },

  respondPairing: async (bridge, code, approve) => {
    try {
      const next = await messagingRespondPairing(bridge, code, approve);
      set((state) => ({
        bridges: replaceBridge(state.bridges, next),
        statusMessage: approve ? `${next.label} pairing approved` : `${next.label} pairing denied`,
        error: null }));
      void get().refresh({ force: true }).catch(() => undefined);
      return next;
    } catch (error) {
      set({ error: errorMessage(error) });
      throw error;
    }
  },

  setConversationalVoice: async (enabled) => {
    try {
      await messagingSetConversationalVoice(enabled);
      set((state) => ({
        state: state.state ? { ...state.state, conversationalVoiceReplies: enabled } : state.state,
        statusMessage: enabled ? "Conversational voice replies on" : "Conversational voice replies off",
        error: null }));
      void get().refresh({ force: true }).catch(() => undefined);
    } catch (error) {
      set({ error: errorMessage(error) });
      throw error;
    }
  },

  receiveMessage: async (bridge, account, text, voiceNote, attachmentKind) => {
    const result = await messagingReceiveMessage({ bridge, account, text, voiceNote, attachmentKind });
    set({ lastMessage: result, statusMessage: result.accepted ? "Bridge message handled" : result.rejectedReason ?? "Bridge message rejected", error: null });
    void get().refresh({ force: true }).catch(() => undefined);
    return result;
  },

  sendMessage: async (bridge, text, voiceNote) => {
    const result = await messagingSendMessage(bridge, text, voiceNote);
    set({ lastSend: result, statusMessage: result.sent ? "Bridge message sent" : "Bridge message skipped", error: null });
    void get().refresh({ force: true }).catch(() => undefined);
    return result;
  },

  assignTask: async (bridge, account, description) => {
    const result = await messagingAssignTask(bridge, account, description);
    set({ lastTask: result, statusMessage: "Bridge task created", error: null });
    void get().refresh({ force: true }).catch(() => undefined);
    return result;
  },

  checkTaskStatus: async (bridge, account, runId) => {
    const result = await messagingCheckTaskStatus(bridge, account, runId);
    set({ lastTask: result, statusMessage: `Task ${result.status}`, error: null });
    return result;
  },

  reviewTask: async (bridge, account, runId, decision, reason) => {
    const result = await messagingReviewTask(bridge, account, runId, decision, reason);
    set({ lastTask: result, statusMessage: `Task ${result.status}`, error: null });
    void get().refresh({ force: true }).catch(() => undefined);
    return result;
  },

  sendProactive: async (text) => {
    await messagingSendProactiveNotification(text);
    set({ statusMessage: "Proactive notification sent", error: null });
    void get().refresh({ force: true }).catch(() => undefined);
  },
}));
