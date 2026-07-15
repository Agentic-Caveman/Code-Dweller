import { create } from "zustand";
import { listenExecutionEvents, type ExecutionEvent } from "../ipc/executionStream";
import { planPending, planRespond, type PlanTask } from "../ipc/planGate";
import { openPanelDocked } from "../panels/panelController";
import { usePreferencesStore } from "./preferencesStore";
import { parseDeliverables, isDisplayableDeliverable, type DeliverableArtifact } from "../lib/deliverableArtifacts";
import { stripSpokenBlocks } from "../lib/spokenSentinel";

/// PLAN-GATE-001: state for the Artifacts tab and the Plan Tasks panel.
/// Reduces plan lifecycle execution events (planArtifactCreated, planAccepted,
/// planRejected, planTaskListCreated, planTaskUpdated,
/// implementationSummaryCreated) into the current plan + live task checklist.

export type PlanArtifactStatus =
  | "awaiting_acceptance"
  | "accepted"
  | "auto_accepted"
  | "rejected";

export interface PlanArtifact {
  planId: string;
  requestId: string | null;
  revision: number;
  markdown: string;
  status: PlanArtifactStatus;
  rejectionNote: string | null;
}

export interface PlanArtifactSlice {
  current: PlanArtifact | null;
  tasks: PlanTask[];
  summary: string | null;
  /** File artifacts the run produced, parsed from the work summary (bug 7). */
  deliverables: DeliverableArtifact[];
  /** True while the tasks panel is shown, anchored to the chat shell. */
  tasksPanelVisible: boolean;
  /** Bumped to ask the viewport to focus the current plan artifact (Artifacts
   *  tab). AgentViewportPanel watches this like the code-mode focus nonces. */
  artifactFocusNonce: number;
}

interface PlanArtifactStore extends PlanArtifactSlice {
  subscribed: boolean;
  /** Artifact tab keys the user has closed in the Artifacts panel; reopenable.
   *  Keys: "plan", "summary", or "file:<path>". Reset when a new plan starts. */
  closedArtifactKeys: string[];
  /** The artifact tab the user last selected, or null to fall back to the first
   *  open tab. */
  activeArtifactKey: string | null;
  ensureSubscribed: () => void;
  accept: () => Promise<boolean>;
  reject: (note: string) => Promise<boolean>;
  cancel: () => Promise<boolean>;
  dismissTasksPanel: () => void;
  /** Request the viewport pull the current implementation plan into focus. */
  focusArtifact: () => void;
  /** Select an artifact tab. */
  setActiveArtifact: (key: string) => void;
  /** Close an artifact tab (keeps it reopenable). */
  closeArtifact: (key: string) => void;
  /** Reopen a previously closed artifact tab and select it. */
  reopenArtifact: (key: string) => void;
  /** Recognize deliverables named in a plain (non-agentic) answer and surface
   *  them in the Artifacts tab. Additive/deduped so it never clobbers an
   *  agentic run's summary-driven deliverables. */
  recognizeAnswerDeliverables: (markdown: string | null | undefined) => void;
  clear: () => void;
}

function str(event: ExecutionEvent, key: string): string | null {
  const value = event[key];
  return typeof value === "string" && value.length > 0 ? value : null;
}

function num(event: ExecutionEvent, key: string): number {
  const value = event[key];
  return typeof value === "number" && Number.isFinite(value) ? value : 0;
}

/** Pure reduction of one plan lifecycle event onto the current slice.
 *  Returns the partial update to apply, or null when the event is not ours. */
export function reducePlanEvent(
  state: PlanArtifactSlice,
  event: ExecutionEvent,
): Partial<PlanArtifactSlice> | null {
  const type = String(event.type ?? "");
  if (type === "planArtifactCreated") {
    const requiresAcceptance = event.requiresAcceptance === true;
    return {
      current: {
        planId: str(event, "planId") ?? "",
        requestId: str(event, "requestId"),
        revision: num(event, "revision") || 1,
        // Strip any ⟦SPOKEN⟧ block the model prepended when read-aloud is on —
        // it belongs to the voice path, never the visible plan/summary markdown.
        markdown: stripSpokenBlocks(str(event, "markdown") ?? ""),
        status: requiresAcceptance ? "awaiting_acceptance" : "auto_accepted",
        rejectionNote: null,
      },
      // A new plan (or revision) supersedes the previous run's artifacts.
      tasks: [],
      summary: null,
      deliverables: [],
    };
  }
  if (type === "planAccepted") {
    if (!state.current) return null;
    return {
      current: {
        ...state.current,
        status: event.auto === true ? "auto_accepted" : "accepted",
      },
    };
  }
  if (type === "planRejected") {
    if (!state.current) return null;
    return {
      current: {
        ...state.current,
        status: "rejected",
        rejectionNote: str(event, "note"),
      },
    };
  }
  if (type === "planTaskListCreated") {
    const tasks = Array.isArray(event.tasks) ? (event.tasks as PlanTask[]) : [];
    return { tasks, tasksPanelVisible: tasks.length > 0 };
  }
  if (type === "planTaskUpdated") {
    const taskId = str(event, "taskId");
    const status = str(event, "status");
    if (!taskId || (status !== "in_progress" && status !== "done")) return null;
    return {
      tasks: state.tasks.map((task) =>
        task.id === taskId ? { ...task, status } : task,
      ),
    };
  }
  if (type === "implementationSummaryCreated") {
    // Strip the ⟦SPOKEN⟧ block before display; parse deliverables from the
    // cleaned text so a path inside the spoken prose can't sneak in either.
    const markdown = stripSpokenBlocks(str(event, "markdown") ?? "") || null;
    return { summary: markdown, deliverables: parseDeliverables(markdown) };
  }
  return null;
}

/** Open + focus the viewport's Artifacts tab, honoring the viewport-default pref. */
function openArtifactViewport(get: () => PlanArtifactStore) {
  const openByDefault =
    usePreferencesStore.getState().preferences?.agentViewportOpenByDefault ?? true;
  if (!openByDefault) return;
  void openPanelDocked("viewport").catch(() => undefined);
  get().focusArtifact();
}

export const usePlanArtifactStore = create<PlanArtifactStore>((set, get) => ({
  current: null,
  tasks: [],
  summary: null,
  deliverables: [],
  tasksPanelVisible: false,
  artifactFocusNonce: 0,
  subscribed: false,
  closedArtifactKeys: [],
  activeArtifactKey: null,
  ensureSubscribed: () => {
    if (get().subscribed) return;
    set({ subscribed: true });
    void listenExecutionEvents((event) => {
      // A new plan supersedes the previous run's tabs — clear closed/active so
      // the fresh artifacts all open. (reducePlanEvent already resets the data.)
      if (String(event.type ?? "") === "planArtifactCreated") {
        set({ closedArtifactKeys: [], activeArtifactKey: null });
      }
      const update = reducePlanEvent(get(), event);
      if (update) set(update);
      // Auto-surface artifacts in the viewport's Artifacts tab so they never
      // require a manual click. Fires both when a plan is created and when the
      // work summary lands carrying displayable deliverables (bug 7). The
      // mode-based viewport auto-open only fires for agentic/code mode, so
      // caveman-agentic planning relies on this. Respects the "Agent Viewport
      // open by default" preference.
      const type = String(event.type ?? "");
      const summaryHasDeliverables =
        type === "implementationSummaryCreated" && (update?.deliverables?.length ?? 0) > 0;
      if (type === "planArtifactCreated" || summaryHasDeliverables) {
        openArtifactViewport(get);
      }
    }).catch(() => {
      set({ subscribed: false });
    });
    // Recover a plan whose planArtifactCreated event fired before this
    // subscription existed (viewport closed during planning, app reload). The
    // backend keeps the gate parked for up to 30 minutes; without this the run
    // waits on an acceptance UI that never renders. Live events win: if a
    // current plan is already present by the time this resolves, keep it.
    void planPending()
      .then((pending) => {
        if (!pending || !pending.markdown) return;
        if (get().current) return;
        set({
          current: {
            planId: pending.planId,
            requestId: pending.requestId,
            revision: pending.revision,
            markdown: pending.markdown,
            status: "awaiting_acceptance",
            rejectionNote: null,
          },
          tasks: [],
          summary: null,
          deliverables: [],
        });
        // A plan recovered on reload is still awaiting review — surface it too.
        openArtifactViewport(get);
      })
      .catch(() => undefined);
  },
  accept: async () => {
    const current = get().current;
    if (!current || current.status !== "awaiting_acceptance") return false;
    const accepted = await planRespond({ planId: current.planId, decision: "accept" });
    // Status flips via the planAccepted event; nothing optimistic needed.
    return accepted;
  },
  reject: async (note: string) => {
    const current = get().current;
    if (!current || current.status !== "awaiting_acceptance") return false;
    return planRespond({ planId: current.planId, decision: "reject", note });
  },
  cancel: async () => {
    const current = get().current;
    if (!current || current.status !== "awaiting_acceptance") return false;
    return planRespond({ planId: current.planId, decision: "cancel" });
  },
  dismissTasksPanel: () => set({ tasksPanelVisible: false }),
  focusArtifact: () => set((state) => ({ artifactFocusNonce: state.artifactFocusNonce + 1 })),
  setActiveArtifact: (key) => set({ activeArtifactKey: key }),
  closeArtifact: (key) =>
    set((state) => ({
      closedArtifactKeys: state.closedArtifactKeys.includes(key)
        ? state.closedArtifactKeys
        : [...state.closedArtifactKeys, key],
      // Drop the selection if the closed tab was active; the panel falls back to
      // the first still-open tab.
      activeArtifactKey: state.activeArtifactKey === key ? null : state.activeArtifactKey,
    })),
  reopenArtifact: (key) =>
    set((state) => ({
      closedArtifactKeys: state.closedArtifactKeys.filter((closed) => closed !== key),
      activeArtifactKey: key,
    })),
  recognizeAnswerDeliverables: (markdown) => {
    const parsed = parseDeliverables(markdown);
    if (parsed.length === 0) return;
    const existing = get().deliverables;
    const seen = new Set(existing.map((artifact) => artifact.path));
    const added = parsed.filter((artifact) => !seen.has(artifact.path));
    if (added.length === 0) return;
    // Displayable-first order, capped, matching parseDeliverables' own contract.
    const merged = [...existing, ...added]
      .sort((a, b) => Number(isDisplayableDeliverable(b)) - Number(isDisplayableDeliverable(a)))
      .slice(0, 6);
    set({ deliverables: merged });
    openArtifactViewport(get);
  },
  clear: () =>
    set({
      current: null,
      tasks: [],
      summary: null,
      deliverables: [],
      tasksPanelVisible: false,
      closedArtifactKeys: [],
      activeArtifactKey: null,
    }),
}));
