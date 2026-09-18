import { beforeEach, describe, expect, test, vi } from "vitest";

/**
 * Opening a WORKING delegated run's surface must not throw.
 *
 * `openSubagent` awaits `openSessionStore(runId)` — which loads the run's
 * session — and only then opens the surface. Its caller discards the promise
 * (`void openSubagent(runId)`), so anything thrown inside that load is silent
 * and the surface simply never appears.
 *
 * Something was thrown. `loadSessionById` reattaches to an in-flight turn when
 * the session has a live run, an attached stream, OR a runtime foreground
 * request — and then rebuilt the streaming assistant bubble by reading
 * `live!.assistantMessageId`. For a delegated run the FIRST two are always
 * absent: the backend started it, so this store recorded no live run and the
 * frontend attached no stream. Once the roster began registering a run's
 * request in the runtime store — so the run's own pane would stop rejecting
 * its live token events — the third became true on its own and the non-null
 * assertion met a null.
 *
 * The shell belongs to the live run it is rebuilt from, so it is gated on that
 * run existing, not on the broader reattach condition.
 */

const harness = vi.hoisted(() => ({ sessionsOnDisk: new Map<string, unknown>() }));

vi.mock("@tauri-apps/api/core", () => ({
  invoke: async (command: string, args?: Record<string, unknown>) => {
    if (command === "load_session") {
      return harness.sessionsOnDisk.get((args?.sessionId as string) ?? "") ?? null;
    }
    if (command === "inference_get_status") return null;
    return [];
  },
}));

vi.mock("@tauri-apps/api/event", () => ({
  listen: async () => () => undefined,
  emit: async () => undefined,
}));

import { createChatHistoryStore, openSessionStore, registerChatHistoryStore, resetChatHistoryRegistryForTests } from "./chatHistoryStore";
import { SESSION_SCHEMA_VERSION } from "../lib/sessionMigration";
import { useSessionRuntimeStore } from "./sessionRuntimeStore";

const RUN = "sess-run-1";
const REQUEST = "run-sess-run-1-bef2a314";

function runSessionOnDisk() {
  return {
    sessionId: RUN,
    createdAt: new Date().toISOString(),
    updatedAt: new Date().toISOString(),
    title: "CODING 1",
    messages: [{ id: "objective-1", role: "user", content: "Create subagent-probe.txt", createdAt: 0 }],
    tokenCount: 0,
    contextSize: 0,
    compactBoundaryMessageCount: 0,
    interactionMode: "caveman",
    permissionMode: "ask",
    editPolicy: "ledger",
    schemaVersion: SESSION_SCHEMA_VERSION,
  };
}

beforeEach(() => {
  resetChatHistoryRegistryForTests();
  harness.sessionsOnDisk.clear();
  harness.sessionsOnDisk.set(RUN, runSessionOnDisk());
  useSessionRuntimeStore.setState({ displayedSessionId: null, bySession: {} });
});

describe("a delegated run's surface opens while the run is working", () => {
  test("loading a run whose only reattach evidence is its runtime entry does not throw", async () => {
    // Exactly what the roster projects for a working run: a foreground request
    // and the backend's assistant message id, with no live run in this store.
    useSessionRuntimeStore.getState().adoptDelegatedRun(RUN, REQUEST, "answer-1");
    expect(useSessionRuntimeStore.getState().bySession[RUN]?.foregroundRequestId).toBe(REQUEST);

    const store = createChatHistoryStore();
    registerChatHistoryStore(store, RUN);
    // The throw happened here, and `openSubagent`'s caller swallowed it.
    await expect(openSessionStore(RUN)).resolves.toBeDefined();

    const state = store.getState();
    expect(state.sessionId).toBe(RUN);
    // Reattached to the run's in-flight turn...
    expect(state.isStreaming).toBe(true);
    expect(state.activeRequestId).toBe(REQUEST);
    expect(state.activeAssistantMessageId).toBe("answer-1");
    // ...without inventing a second assistant bubble. The run's own surface
    // builds the streaming shell from the roster; this store has no live run
    // to rebuild one from.
    expect(state.messages.map((message) => message.id)).toEqual(["objective-1"]);
  });

  test("a run with no runtime entry still loads as a plain, settled transcript", async () => {
    const store = createChatHistoryStore();
    registerChatHistoryStore(store, RUN);
    await expect(openSessionStore(RUN)).resolves.toBeDefined();
    const state = store.getState();
    expect(state.isStreaming).toBe(false);
    expect(state.activeRequestId).toBeNull();
    expect(state.messages.map((message) => message.id)).toEqual(["objective-1"]);
  });
});
