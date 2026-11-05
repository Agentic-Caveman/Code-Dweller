import { beforeEach, describe, expect, test } from "bun:test";
import { useWorkspaceDisclosureStore, workspaceDisclosureFor } from "./workspaceDisclosureStore";
import { createChatHistoryStore } from "./chatHistoryStore";

describe("Workspace disclosure is the user's, per session and section — never per mode (§4.5)", () => {
  beforeEach(() => useWorkspaceDisclosureStore.setState({ bySession: {} }));

  test("choices are scoped to one session and one stable section id", () => {
    const store = useWorkspaceDisclosureStore.getState();
    store.setSectionOpen("a", "changes", false);
    store.setPaneOpen("a", true);
    store.setProgressExpanded("b", true);
    const state = useWorkspaceDisclosureStore.getState();
    expect(workspaceDisclosureFor(state, "a")).toEqual({ sections: { changes: false }, pane: true });
    expect(workspaceDisclosureFor(state, "b")).toEqual({ sections: {}, progressExpanded: true });
    expect(workspaceDisclosureFor(state, "c")).toEqual({ sections: {} });
  });

  test("no choice is a stable 'follow the default', not a fresh object per read", () => {
    const state = useWorkspaceDisclosureStore.getState();
    expect(workspaceDisclosureFor(state, "nobody")).toBe(workspaceDisclosureFor(state, "someone-else"));
  });

  test("a cold-reload snapshot restores choices but never overrides one made since", () => {
    const store = useWorkspaceDisclosureStore.getState();
    store.setSectionOpen("a", "sources", true);
    store.hydrate("a", { sections: { sources: false, outputs: false }, pane: false, historyOpen: true });
    expect(workspaceDisclosureFor(useWorkspaceDisclosureStore.getState(), "a")).toEqual({
      sections: { sources: true, outputs: false },
      pane: false,
      historyOpen: true,
    });
  });

  test("switching modes writes no disclosure choice", async () => {
    useWorkspaceDisclosureStore.getState().setSectionOpen("a", "changes", false);
    const before = useWorkspaceDisclosureStore.getState().bySession;
    const chat = createChatHistoryStore();
    for (const mode of ["code", "caveman", "agentic"] as const) await chat.getState().setInteractionMode(mode, { persist: false });
    expect(useWorkspaceDisclosureStore.getState().bySession).toBe(before);
  });

  test("View all choices stay independent and survive hydration without overriding live choices", () => {
    const store = useWorkspaceDisclosureStore.getState();
    store.setSectionExpanded("a", "sources", true);
    store.setSectionExpanded("a", "outputs", false);
    store.hydrate("a", { sections: {}, expandedSections: { sources: false, outputs: true, subagents: true } });
    expect(workspaceDisclosureFor(useWorkspaceDisclosureStore.getState(), "a").expandedSections)
      .toEqual({ sources: true, outputs: false, subagents: true });
    expect(workspaceDisclosureFor(useWorkspaceDisclosureStore.getState(), "b").expandedSections).toBeUndefined();
  });
});
