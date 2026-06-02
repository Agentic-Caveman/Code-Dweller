import { create } from "zustand";
import { listenExecutionEvents, type ExecutionEvent } from "../ipc/executionStream";
import {
  hintsDisableAll,
  hintsDismiss,
  hintsGetState,
  hintsMarkFired,
  hintsResetAll,
  hintsSetGlobalEnabled,
  type HintId,
  type HintRecord,
  type HintStateSnapshot,
} from "../ipc/hints";

export type { HintId, HintRecord, HintStateSnapshot };

export interface HintDefinition {
  id: HintId;
  title: string;
  body: string;
  targetSelector: string;
}

export interface ActiveHint extends HintDefinition {
  triggeredAt: number;
  source: string;
}

const HINT_DEFINITIONS: Record<HintId, HintDefinition> = {
  task_board_opened: {
    id: "task_board_opened",
    title: "Add tasks where the board already lives",
    body: "Start with the input here; the board will keep the work tied to live execution state.",
    targetSelector: "[data-task-add-input]",
  },
  model_loaded: {
    id: "model_loaded",
    title: "Tune offload after loading",
    body: "This slider is where you trade speed, VRAM, and stability after a local model is ready.",
    targetSelector: "[data-layer-offload-slider], [data-offload-slider]",
  },
  task_completed: {
    id: "task_completed",
    title: "Review before it disappears",
    body: "Completed work pauses here so you can inspect activity, accept the result, or send it back.",
    targetSelector: "[data-task-status='pending_user_review'], [data-task-activity-modal], [data-task-activity-button]",
  },
  context_compact: {
    id: "context_compact",
    title: "Compact before the window gets tight",
    body: "When context grows, compaction preserves the useful trail and keeps the next request grounded.",
    targetSelector: "[data-compact-behavior-target], [data-token-counter='composer']",
  },
  frontier_connected: {
    id: "frontier_connected",
    title: "Frontier models join the same switcher",
    body: "Connected providers show up here alongside local routing, so model choice stays in one place.",
    targetSelector: "[data-model-switcher], [data-model-control-tab='Frontier']",
  },
  autonomous_enabled: {
    id: "autonomous_enabled",
    title: "Autonomous is powerful, FAFO is louder",
    body: "Autonomous mode can act without the usual rhythm. Keep the hard-boundary prompts in mind.",
    targetSelector: "[data-autonomous-mode-target], [data-autonomous-preapproval-panel]",
  },
  incognito_enabled: {
    id: "incognito_enabled",
    title: "Private sessions stay private",
    body: "Incognito blocks durable memory writes and keeps the session from becoming long-term context.",
    targetSelector: "[data-composer-toggle='incognito']",
  },
  session_deleted: {
    id: "session_deleted",
    title: "Deleted sessions go through trash",
    body: "Session deletion is staged for recovery first; permanent cleanup belongs to the trash flow.",
    targetSelector: "[data-session-delete], [data-session-delete-all]",
  },
};

const DEFAULT_RECORD: HintRecord = {
  enabled: true,
  fired: false,
  firedAt: null,
  dismissedAt: null,
};

interface HintStore {
  globalEnabled: boolean;
  records: Record<HintId, HintRecord>;
  activeHint: ActiveHint | null;
  helpMode: boolean;
  initialized: boolean;
  eventSubscriptionActive: boolean;
  lastError: string | null;
  lastShowMeAroundSource: string | null;
  triggeredIds: HintId[];
  definitions: Record<HintId, HintDefinition>;
  initialize: () => Promise<HintStateSnapshot>;
  hydrate: (snapshot: HintStateSnapshot) => void;
  triggerHint: (hintId: HintId, source?: string) => Promise<boolean>;
  acceptExecutionEvent: (event: ExecutionEvent) => Promise<HintId | null>;
  dismissActive: (reason?: "manual" | "auto") => Promise<void>;
  disableAll: () => Promise<void>;
  setGlobalEnabled: (enabled: boolean) => Promise<void>;
  resetAll: () => Promise<void>;
  showMeAround: (source: string) => Promise<void>;
  toggleHelpMode: () => void;
  setHelpMode: (enabled: boolean) => void;
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

function normalizeRecords(snapshot: HintStateSnapshot): Record<HintId, HintRecord> {
  const records = {} as Record<HintId, HintRecord>;
  for (const hintId of Object.keys(HINT_DEFINITIONS) as HintId[]) {
    records[hintId] = snapshot.hints[hintId] ?? { ...DEFAULT_RECORD };
  }
  return records;
}

function errorText(error: unknown) {
  if (error instanceof Error) return error.message;
  return String(error);
}

function percentFromEvent(event: ExecutionEvent): number {
  const max = Number(event.max ?? event.contextMax ?? 0);
  const contextSize = Number(event.context_size ?? event.contextSize ?? event.current ?? 0);
  return max > 0 ? Math.round((contextSize / max) * 100) : 0;
}

function hintForExecutionEvent(event: ExecutionEvent): HintId | null {
  if (event.type === "modelLoaded") return "model_loaded";
  if (event.type === "taskCompleted") return "task_completed";
  if (event.type === "taskStateChanged" && event.status === "completed") return "task_completed";
  if (event.type === "compactFired") return "context_compact";
  if (event.type === "tokenCount" && percentFromEvent(event) >= 70) return "context_compact";
  return null;
}

let subscribed = false;

export const useHintStore = create<HintStore>((set, get) => ({
  globalEnabled: true,
  records: Object.fromEntries(
    (Object.keys(HINT_DEFINITIONS) as HintId[]).map((hintId) => [hintId, { ...DEFAULT_RECORD }]),
  ) as Record<HintId, HintRecord>,
  activeHint: null,
  helpMode: false,
  initialized: false,
  eventSubscriptionActive: false,
  lastError: null,
  lastShowMeAroundSource: null,
  triggeredIds: [],
  definitions: HINT_DEFINITIONS,

  initialize: async () => {
    const snapshot = await hintsGetState();
    get().hydrate(snapshot);
    ensureHintEngineSubscription();
    return snapshot;
  },

  hydrate: (snapshot) => {
    set({
      globalEnabled: snapshot.globalEnabled,
      records: normalizeRecords(snapshot),
      initialized: true,
      lastError: null,
    });
  },

  triggerHint: async (hintId, source = "surface") => {
    if (!get().initialized) {
      await get().initialize().catch((error: unknown) => {
        set({ lastError: errorText(error) });
      });
    }
    const state = get();
    const record = state.records[hintId] ?? DEFAULT_RECORD;
    if (!state.globalEnabled || !record.enabled || record.fired || state.activeHint) return false;
    const definition = state.definitions[hintId];
    const snapshot = await hintsMarkFired(hintId, source);
    set({
      globalEnabled: snapshot.globalEnabled,
      records: normalizeRecords(snapshot),
      activeHint: { ...definition, triggeredAt: Date.now(), source },
      triggeredIds: [...state.triggeredIds, hintId],
      lastError: null,
    });
    return true;
  },

  acceptExecutionEvent: async (event) => {
    const hintId = hintForExecutionEvent(event);
    if (!hintId) return null;
    const fired = await get().triggerHint(hintId, `execution:${event.type}`);
    return fired ? hintId : null;
  },

  dismissActive: async () => {
    const active = get().activeHint;
    if (!active) return;
    set({ activeHint: null });
    const snapshot = await hintsDismiss(active.id);
    get().hydrate(snapshot);
  },

  disableAll: async () => {
    const snapshot = await hintsDisableAll();
    set({ activeHint: null });
    get().hydrate(snapshot);
  },

  setGlobalEnabled: async (enabled) => {
    const snapshot = await hintsSetGlobalEnabled(enabled);
    get().hydrate(snapshot);
  },

  resetAll: async () => {
    const snapshot = await hintsResetAll();
    set({ activeHint: null, triggeredIds: [] });
    get().hydrate(snapshot);
  },

  showMeAround: async (source) => {
    const snapshot = await hintsResetAll();
    set({ activeHint: null, triggeredIds: [], lastShowMeAroundSource: source });
    get().hydrate(snapshot);
  },

  toggleHelpMode: () => set((state) => ({ helpMode: !state.helpMode })),
  setHelpMode: (enabled) => set({ helpMode: enabled }),
}));

export function ensureHintEngineSubscription() {
  if (subscribed) return;
  subscribed = true;

  if (hasTauriRuntime()) {
    void listenExecutionEvents((event) => {
      void useHintStore.getState().acceptExecutionEvent(event);
    })
      .then(() => {
        useHintStore.setState({ eventSubscriptionActive: true });
      })
      .catch((error) => {
        useHintStore.setState({ lastError: errorText(error), eventSubscriptionActive: false });
      });
  } else {
    window.addEventListener("codedweller:hint-probe-event", (event) => {
      void useHintStore.getState().acceptExecutionEvent((event as CustomEvent<ExecutionEvent>).detail);
    });
    useHintStore.setState({ eventSubscriptionActive: true });
  }
}
