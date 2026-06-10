import { create } from "zustand";
import {
  messagingAssignTask,
  messagingCheckTaskStatus,
  messagingConnectBridge,
  messagingDisconnectBridge,
  messagingGetState,
  messagingReceiveMessage,
  messagingReviewTask,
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

const MESSAGING_REFRESH_STALE_MS = 30_000;
let refreshInFlight: Promise<MessagingState> | null = null;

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
  addAllowlistAccount: (bridge: MessagingBridgeId, account: string) => Promise<MessagingBridgeCard>;
  receiveMessage: (bridge: MessagingBridgeId, account: string, text: string, voiceNote?: boolean, attachmentKind?: string) => Promise<MessagingMessageResult>;
  sendMessage: (bridge: MessagingBridgeId, text: string, voiceNote?: boolean) => Promise<MessagingSendResult>;
  assignTask: (bridge: MessagingBridgeId, account: string, description: string) => Promise<MessagingTaskResult>;
  checkTaskStatus: (bridge: MessagingBridgeId, account: string, taskId: string) => Promise<MessagingTaskResult>;
  reviewTask: (bridge: MessagingBridgeId, account: string, taskId: string, decision: MessagingReviewDecision, reason?: string) => Promise<MessagingTaskResult>;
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
    const current = get();
    const now = Date.now();
    if (!options?.force && current.state && current.hydrated && now - current.lastRefreshAt < MESSAGING_REFRESH_STALE_MS) {
      return current.state;
    }

    if (refreshInFlight) return refreshInFlight;

    refreshInFlight = (async () => {
      const hasCachedState = Boolean(get().state);
      set({ isLoading: !hasCachedState, isRefreshing: hasCachedState, error: null });
      try {
        const state = await messagingGetState();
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
        statusMessage: `${next.label} connected`,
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

  addAllowlistAccount: async (bridge, account) => {
    const current = get().bridges.find((candidate) => candidate.id === bridge);
    const accounts = [...(current?.allowlist ?? []), account].filter((value) => value.trim().length > 0);
    const next = await messagingUpdateAllowlist({ bridge, accounts });
    set((state) => ({
      bridges: replaceBridge(state.bridges, next),
      statusMessage: `${next.label} allowlist updated`,
      error: null }));
    void get().refresh({ force: true }).catch(() => undefined);
    return next;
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

  checkTaskStatus: async (bridge, account, taskId) => {
    const result = await messagingCheckTaskStatus(bridge, account, taskId);
    set({ lastTask: result, statusMessage: `Task ${result.status}`, error: null });
    return result;
  },

  reviewTask: async (bridge, account, taskId, decision, reason) => {
    const result = await messagingReviewTask(bridge, account, taskId, decision, reason);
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
