import { describe, expect, test } from "bun:test";
import {
  createChatHistoryStore,
  findChatHistoryStore,
  registerChatHistoryStore,
} from "./chatHistoryStore";
import { useSurfaceFocusStore } from "./surfaceFocusStore";

/**
 * Work that arrives from outside the UI — an agent run, a messaging bridge, a
 * background turn — updates the session that owns it, never the one on screen.
 *
 * Each of these had the same shape before: compare the event's session against
 * "the current session" and act only on a match, which meant a background
 * session updated nothing and the displayed one updated by coincidence.
 */
describe("background work updates its owning session", () => {
  test("an agent-run event reconciles the session it names, not the focused one", async () => {
    const owner = createChatHistoryStore();
    const onScreen = createChatHistoryStore();
    registerChatHistoryStore(owner, "run-owner");
    registerChatHistoryStore(onScreen, "run-on-screen");
    useSurfaceFocusStore.getState().setSurfaceSession("probe-surface", "run-on-screen");

    const reconciled: string[] = [];
    owner.setState({ reconcileSession: async (id: string) => void reconciled.push(`owner:${id}`) } as never);
    onScreen.setState({ reconcileSession: async (id: string) => void reconciled.push(`screen:${id}`) } as never);

    // What agentRunStore now does with payload.parentSessionId.
    const payload = { parentSessionId: "run-owner" };
    await findChatHistoryStore(payload.parentSessionId)?.getState().reconcileSession(payload.parentSessionId);

    expect(reconciled).toEqual(["owner:run-owner"]);
  });

  test("a bridge turn resolves the route's session, not the desktop's", () => {
    const attached = createChatHistoryStore();
    const desktop = createChatHistoryStore();
    registerChatHistoryStore(attached, "bridge-attached");
    registerChatHistoryStore(desktop, "bridge-desktop");
    useSurfaceFocusStore.getState().setSurfaceSession("probe-surface", "bridge-desktop");

    const route = { target: "desktop" as const, attachedSessionId: "bridge-attached" };
    const resolved = findChatHistoryStore(route.attachedSessionId);

    expect(resolved).toBe(attached);
    expect(resolved).not.toBe(desktop);
  });

  test("a bridge conversation for an unmounted session keeps its own store", () => {
    const mounted = createChatHistoryStore();
    registerChatHistoryStore(mounted, "bridge-mounted");

    // storeForSession: a mounted surface owns it, otherwise the bridge does.
    expect(findChatHistoryStore("bridge-mounted")).toBe(mounted);
    expect(findChatHistoryStore("bridge-background")).toBeNull();
  });

  test("focus moving does not change which session background work reaches", async () => {
    const owner = createChatHistoryStore();
    registerChatHistoryStore(owner, "bg-owner");

    const seen: string[] = [];
    owner.setState({ reconcileSession: async (id: string) => void seen.push(id) } as never);

    useSurfaceFocusStore.getState().setSurfaceSession("probe-surface", "bg-owner");
    await findChatHistoryStore("bg-owner")?.getState().reconcileSession("bg-owner");
    useSurfaceFocusStore.getState().setSurfaceSession("probe-surface", "somewhere-else");
    await findChatHistoryStore("bg-owner")?.getState().reconcileSession("bg-owner");

    expect(seen).toEqual(["bg-owner", "bg-owner"]);
  });
});
