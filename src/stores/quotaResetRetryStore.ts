import { create } from "zustand";

const STORAGE_KEY = "codedweller.quota-reset-retry.v1";

export interface PendingQuotaRetry {
  sessionId: string;
  assistantMessageId: string;
  providerId: string;
  modelId: string;
  resetAt: string;
}

interface QuotaRetryState {
  enabled: Record<string, boolean>;
  observed: string[];
  pending: Record<string, PendingQuotaRetry>;
  setEnabled: (providerId: string, enabled: boolean) => void;
  observedReset: (providerId: string) => void;
  schedule: (retry: PendingQuotaRetry) => void;
  cancel: (sessionId: string) => void;
  claim: (sessionId: string, assistantId: string) => boolean;
}

function hydrate(): Pick<QuotaRetryState, "enabled" | "observed" | "pending"> {
  try {
    const parsed = JSON.parse(localStorage.getItem(STORAGE_KEY) ?? "{}") as Partial<QuotaRetryState> | null;
    const enabled = parsed?.enabled && typeof parsed.enabled === "object" && !Array.isArray(parsed.enabled)
      ? Object.fromEntries(Object.entries(parsed.enabled).filter(([, value]) => typeof value === "boolean"))
      : {};
    const observed = Array.isArray(parsed?.observed)
      ? parsed.observed.filter((id): id is string => typeof id === "string") : [];
    const pending = parsed?.pending && typeof parsed.pending === "object" && !Array.isArray(parsed.pending)
      ? Object.fromEntries(Object.entries(parsed.pending).filter(([sessionId, value]) => {
        const retry = value as Partial<PendingQuotaRetry> | null;
        return Boolean(retry && typeof retry.sessionId === "string" && retry.sessionId === sessionId
          && typeof retry.assistantMessageId === "string" && typeof retry.providerId === "string"
          && typeof retry.modelId === "string" && typeof retry.resetAt === "string"
          && Number.isFinite(Date.parse(retry.resetAt)));
      })) : {};
    return { enabled, observed, pending };
  } catch { return { enabled: {}, observed: [], pending: {} }; }
}

function persist(state: QuotaRetryState) {
  try { localStorage.setItem(STORAGE_KEY, JSON.stringify({
    enabled: state.enabled, observed: state.observed, pending: state.pending,
  })); } catch { /* Preference storage is best-effort; no implicit retry on failure. */ }
}

export const useQuotaResetRetryStore = create<QuotaRetryState>((set, get) => ({
  ...hydrate(),
  setEnabled: (providerId, enabled) => {
    set((state) => {
      const pending = Object.fromEntries(Object.entries(state.pending).filter(([, item]) =>
        enabled || item.providerId !== providerId));
      return { enabled: { ...state.enabled, [providerId]: enabled }, pending };
    });
    persist(get());
  },
  observedReset: (providerId) => {
    if (get().observed.includes(providerId)) return;
    set((state) => ({ observed: [...state.observed, providerId] }));
    persist(get());
  },
  schedule: (retry) => {
    if (!get().enabled[retry.providerId] || !Number.isFinite(Date.parse(retry.resetAt))) return;
    set((state) => ({ pending: { ...state.pending, [retry.sessionId]: retry } }));
    persist(get());
  },
  cancel: (sessionId) => {
    if (!get().pending[sessionId]) return;
    set((state) => {
      const pending = { ...state.pending };
      delete pending[sessionId];
      return { pending };
    });
    persist(get());
  },
  claim: (sessionId, assistantId) => {
    const pending = get().pending[sessionId];
    if (!pending || pending.assistantMessageId !== assistantId) return false;
    get().cancel(sessionId); // Durable consume BEFORE attempting execution.
    return true;
  },
}));

export function supportsQuotaReset(providerId: string, observed: string[]): boolean {
  return ["chatgpt", "cline-pass", "openai", "anthropic", "claude-subscription"].includes(providerId)
    || observed.includes(providerId);
}
