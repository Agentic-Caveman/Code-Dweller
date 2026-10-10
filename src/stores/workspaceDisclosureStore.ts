import { create } from "zustand";

/**
 * The user's own open/closed choices for the Workspace pane and its sections.
 *
 * Presentation state only, and deliberately keyed by session and stable
 * section id — never by interaction mode. That is what makes the precedence
 * rule hold: an explicit choice beats unresolved attention, which beats
 * automatic arrival, which beats the mode default; and switching modes never
 * opens, closes, expands or collapses anything, because no choice here knows
 * which mode made it.
 *
 * Absence of a key means "no choice made" — follow the projection's default.
 */
export interface WorkspaceDisclosure {
  /** Explicit pane open/closed choice. */
  pane?: boolean;
  /** Explicit per-section open/closed choices, by section id. */
  sections: Record<string, boolean>;
  /** View all choices, separate from opening a section's compact overview. */
  expandedSections?: Record<string, boolean>;
  /** Progress shows the whole task list rather than its rolling window. */
  progressExpanded?: boolean;
  /** Completed Subagent history is shown. */
  historyOpen?: boolean;
}

const EMPTY: WorkspaceDisclosure = Object.freeze({ sections: Object.freeze({}) }) as WorkspaceDisclosure;

interface WorkspaceDisclosureStore {
  bySession: Record<string, WorkspaceDisclosure>;
  setPaneOpen: (sessionId: string, open: boolean) => void;
  setSectionOpen: (sessionId: string, sectionId: string, open: boolean) => void;
  setSectionExpanded: (sessionId: string, sectionId: string, expanded: boolean) => void;
  setProgressExpanded: (sessionId: string, expanded: boolean) => void;
  setHistoryOpen: (sessionId: string, open: boolean) => void;
  hydrate: (sessionId: string, snapshot: WorkspaceDisclosure) => void;
  forgetSession: (sessionId: string) => void;
}

function update(
  state: WorkspaceDisclosureStore,
  sessionId: string,
  change: (current: WorkspaceDisclosure) => WorkspaceDisclosure,
): Partial<WorkspaceDisclosureStore> {
  const key = sessionId.trim();
  if (!key) return {};
  return { bySession: { ...state.bySession, [key]: change(state.bySession[key] ?? EMPTY) } };
}

export const useWorkspaceDisclosureStore = create<WorkspaceDisclosureStore>((set) => ({
  bySession: {},
  setPaneOpen: (sessionId, open) => set((state) => update(state, sessionId, (current) => ({ ...current, pane: open }))),
  setSectionOpen: (sessionId, sectionId, open) => set((state) => update(state, sessionId, (current) => ({
    ...current,
    sections: { ...current.sections, [sectionId]: open },
  }))),
  setSectionExpanded: (sessionId, sectionId, expanded) => set((state) => update(state, sessionId, (current) => ({
    ...current,
    expandedSections: { ...current.expandedSections, [sectionId]: expanded },
  }))),
  setProgressExpanded: (sessionId, expanded) => set((state) => update(state, sessionId, (current) => ({ ...current, progressExpanded: expanded }))),
  setHistoryOpen: (sessionId, open) => set((state) => update(state, sessionId, (current) => ({ ...current, historyOpen: open }))),
  // A persisted snapshot never overrides a choice made in this run.
  hydrate: (sessionId, snapshot) => set((state) => update(state, sessionId, (current) => ({
    ...snapshot,
    ...current,
    sections: { ...snapshot.sections, ...current.sections },
    ...((snapshot.expandedSections || current.expandedSections) && {
      expandedSections: { ...snapshot.expandedSections, ...current.expandedSections },
    }),
  }))),
  forgetSession: (sessionId) => set((state) => {
    const bySession = { ...state.bySession };
    delete bySession[sessionId];
    return { bySession };
  }),
}));

export function workspaceDisclosureFor(
  state: Pick<WorkspaceDisclosureStore, "bySession">,
  sessionId: string | null,
): WorkspaceDisclosure {
  return (sessionId ? state.bySession[sessionId.trim()] : undefined) ?? EMPTY;
}
