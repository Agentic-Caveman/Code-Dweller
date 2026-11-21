import { afterEach, beforeEach, describe, expect, mock, test } from "bun:test";

/**
 * Drives the real session-opening path, not two hand-made stores.
 *
 * The failure this pins down: a surface used to hold one store and
 * `loadSessionById` poured whatever session you opened into it. Both ids then
 * resolved to that one instance, so session A's messages, live runs and model
 * bindings were simply gone while `findChatHistoryStore(A)` still answered.
 */
const loaded: string[] = [];

// Capture the real module first, then override only the one call the session
// load path makes. Everything else in the IPC surface stays real, so this
// exercises production navigation rather than a reimplementation of it.
const actualSessions = await import("../ipc/sessions");
const originalLoadSession = actualSessions.loadSession;

mock.module("../ipc/sessions", () => ({
  ...actualSessions,
  loadSession: async (sessionId: string) => {
    loaded.push(sessionId);
    return {
      ...(await originalLoadSession(sessionId).catch(() => ({}))),
      sessionId,
      revision: 1,
      title: `title-${sessionId}`,
      messages: [
        {
          id: `${sessionId}-m1`,
          role: "user",
          content: `hello from ${sessionId}`,
          status: "ready",
          createdAt: 1,
        },
      ],
      workspaceRoot: `E:/${sessionId}`,
      interactionMode: "caveman",
      editPolicy: "ledger",
    };
  },
}));

// Loading a session kicks off a plan-gate read in the background. It is not
// what this file is testing and there is no Tauri runtime here, so it is stubbed
// rather than left to reject into the test output.
const actualPlanGate = await import("../ipc/planGate");
mock.module("../ipc/planGate", () => ({ ...actualPlanGate, plansForSession: async () => [] }));

const { findChatHistoryStore, openSessionStore, resetChatHistoryRegistryForTests } = await import(
  "./chatHistoryStore"
);
const { useSurfaceFocusStore } = await import("./surfaceFocusStore");
const { openSessionInFocusedSurface, sessionCatalogTargetSurfaceId } = await import("./sessionCatalog");

describe("production navigation keeps each session's store", () => {
  beforeEach(() => {
    loaded.length = 0;
    resetChatHistoryRegistryForTests();
    useSurfaceFocusStore.setState({ sessionBySurface: {}, focusedSurfaceId: null });
  });

  afterEach(() => {
    resetChatHistoryRegistryForTests();
  });

  test("opening B in the same surface leaves A with its own store and state", async () => {
    const storeA = await openSessionStore("nav-a");
    const storeB = await openSessionStore("nav-b");

    expect(storeA).not.toBe(storeB);
    expect(findChatHistoryStore("nav-a")).toBe(storeA);
    expect(findChatHistoryStore("nav-b")).toBe(storeB);

    // Each store still holds its own session, not the other's.
    expect(storeA.getState().sessionId).toBe("nav-a");
    expect(storeB.getState().sessionId).toBe("nav-b");
    expect(storeA.getState().messages[0]?.content).toBe("hello from nav-a");
    expect(storeB.getState().messages[0]?.content).toBe("hello from nav-b");
    expect(storeA.getState().workspaceRoot).toBe("E:/nav-a");
    expect(storeB.getState().workspaceRoot).toBe("E:/nav-b");
  });

  test("the surface routes to B while A keeps everything it had", async () => {
    const storeA = await openSessionStore("route-a");
    useSurfaceFocusStore.getState().setSurfaceSession("surface-1", "route-a");
    storeA.setState({ sessionTitle: "A's own title" });

    // The real navigation entry point used by the drawer, dashboard and Pulse.
    const opened = await openSessionInFocusedSurface("route-b");
    expect(opened).toBe(true);

    // The surface now shows B...
    expect(useSurfaceFocusStore.getState().sessionBySurface["surface-1"]).toBe("route-b");
    // ...and A is untouched and still resolvable.
    expect(findChatHistoryStore("route-a")).toBe(storeA);
    expect(storeA.getState().sessionId).toBe("route-a");
    expect(storeA.getState().sessionTitle).toBe("A's own title");
    expect(findChatHistoryStore("route-b")).not.toBe(storeA);
  });

  test("a focused workstation panel is not an ordinary chat-navigation target", () => {
    useSurfaceFocusStore.getState().setSurfaceSession("surface-1", "route-a");
    useSurfaceFocusStore.getState().setSurfaceSession("panel:route-a:files", "route-a");
    useSurfaceFocusStore.getState().focusSurface("panel:route-a:files");

    expect(sessionCatalogTargetSurfaceId()).toBe("surface-1");
  });

  test("re-opening a session reuses its store rather than re-loading it", async () => {
    const first = await openSessionStore("reuse-a");
    loaded.length = 0;
    const again = await openSessionStore("reuse-a");

    expect(again).toBe(first);
    expect(loaded).toEqual([]); // already hydrated; no second backend read
  });

  test("opening an already-mounted Pulse from Workshop refreshes backend-appended tool history", async () => {
    const pulseId = "sess-pulse-tech";
    const pulseStore = await openSessionStore(pulseId);
    useSurfaceFocusStore.getState().setSurfaceSession("surface-1", "ordinary-main");
    loaded.length = 0;

    const opened = await openSessionInFocusedSurface(pulseId, { refreshFromDisk: true });
    expect(opened).toBe(true);
    expect(loaded.length).toBe(1);
    expect(findChatHistoryStore(pulseId)).toBe(pulseStore);
    expect(useSurfaceFocusStore.getState().sessionBySurface["surface-1"]).toBe(pulseId);
  });

  test("the registry never maps two sessions to one store", async () => {
    const storeA = await openSessionStore("map-a");
    const storeB = await openSessionStore("map-b");

    const instances = new Set([findChatHistoryStore("map-a"), findChatHistoryStore("map-b")]);
    expect(instances.size).toBe(2);
    expect(storeA).not.toBe(storeB);
  });

  test("a store refuses to load a session that is not its own", async () => {
    const storeA = await openSessionStore("refuse-a");
    // The repointing that used to be the navigation path is now an error, so it
    // cannot silently happen again anywhere in the tree.
    await expect(storeA.getState().loadSessionById("refuse-b")).rejects.toThrow(
      /cannot load session refuse-b/,
    );
    expect(storeA.getState().sessionId).toBe("refuse-a");
  });

  test("an unknown session still resolves to nothing", async () => {
    await openSessionStore("known-a");
    expect(findChatHistoryStore("never-opened")).toBeNull();
  });

  test("eight sessions resolve to eight distinct stores", async () => {
    const ids = ["s1", "s2", "s3", "s4", "s5", "s6", "s7", "s8"];
    const stores = [];
    for (const id of ids) stores.push(await openSessionStore(id));

    expect(new Set(stores).size).toBe(8);
    for (const id of ids) {
      expect(findChatHistoryStore(id)?.getState().sessionId).toBe(id);
    }
  });
});
