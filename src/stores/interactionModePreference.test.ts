import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { createChatHistoryStore, resetChatHistoryRegistryForTests, resetChatHistoryStoreState } from "./chatHistoryStore";

const calls = vi.hoisted(() => ({ invoke: vi.fn(), ordinal: 0 }));
vi.mock("../diagnostics/transitionInstrumentation", async (importOriginal) => ({
  ...await importOriginal<typeof import("../diagnostics/transitionInstrumentation")>(),
  invoke: calls.invoke,
}));

const KEY = "codedweller.lastInteractionMode";
let storage: Map<string, string>;
beforeEach(() => {
  storage = new Map();
  vi.stubGlobal("localStorage", {
    getItem: (key: string) => storage.get(key) ?? null,
    setItem: (key: string, value: string) => storage.set(key, value),
  });
  calls.invoke.mockReset();
  calls.invoke.mockImplementation(async (command: string, args: Record<string, unknown> = {}) => {
    if (command === "create_session") return {
      sessionId: `mode-session-${++calls.ordinal}`, revision: 1,
      createdAt: "2026-10-07T00:00:00Z", updatedAt: "2026-10-07T00:00:00Z",
      messages: [], tokenCount: 0, contextSize: 0, compactBoundaryMessageCount: 0,
      title: "New session", permissionMode: "ask", interactionMode: args.interactionMode ?? "caveman",
    };
    return [];
  });
});
afterEach(() => { resetChatHistoryRegistryForTests(); vi.unstubAllGlobals(); });

describe("new-session interaction mode", () => {
  test("fresh stores and resets read the remembered mode from persistent storage", () => {
    storage.set(KEY, "code");
    const store = createChatHistoryStore();
    expect(store.getState().interactionMode).toBe("code");
    store.setState({ interactionMode: "caveman" });
    resetChatHistoryStoreState(store);
    expect(store.getState().interactionMode).toBe("code");
    storage.set(KEY, "agentic");
    expect(createChatHistoryStore().getState().interactionMode).toBe("agentic");
  });

  test("a user mode change seeds new sessions without changing an existing session", async () => {
    const existing = createChatHistoryStore();
    existing.setState({ interactionMode: "agentic" });
    const current = createChatHistoryStore();
    current.setState({ saveCurrentSession: async () => null });
    await current.getState().setInteractionMode("code");
    expect(storage.get(KEY)).toBe("code");
    expect(createChatHistoryStore().getState().interactionMode).toBe("code");
    expect(existing.getState().interactionMode).toBe("agentic");
  });

  test("explicit creation and lazy creation persist the chosen initial mode through IPC", async () => {
    storage.set(KEY, "code");
    const explicit = createChatHistoryStore();
    await explicit.getState().createNewSession();
    expect(explicit.getState().interactionMode).toBe("code");
    const lazy = createChatHistoryStore();
    await lazy.getState().ensureSession();
    const creates = calls.invoke.mock.calls.filter(([command]) => command === "create_session");
    expect(creates).toHaveLength(2);
    expect(creates.every(([, args]) => args?.interactionMode === "code")).toBe(true);
  });

  test("invalid or unavailable storage keeps session creation usable", async () => {
    storage.set(KEY, "invalid");
    expect(createChatHistoryStore().getState().interactionMode).toBe("caveman");
    vi.stubGlobal("localStorage", { getItem() { throw new Error("blocked"); }, setItem() { throw new Error("blocked"); } });
    const store = createChatHistoryStore();
    store.setState({ saveCurrentSession: async () => null });
    await store.getState().setInteractionMode("code");
    expect(store.getState().interactionMode).toBe("code");
  });

  test("background mode changes can preserve the desktop's remembered mode", async () => {
    storage.set(KEY, "code");
    const background = createChatHistoryStore();
    background.setState({ saveCurrentSession: async () => null });
    await background.getState().setInteractionMode("caveman", { remember: false });
    expect(background.getState().interactionMode).toBe("caveman");
    expect(storage.get(KEY)).toBe("code");
  });
});
