import { beforeEach, describe, expect, mock, test } from "bun:test";

/**
 * A run pane's meter moves while its own run streams.
 *
 * `tokenCount` payloads are admitted only when the request they name is one of
 * that session's foreground runs — an attribution guard, so one run's pressure
 * never lands on another session's meter. The runtime store that answers
 * "which request?" was written by exactly one thing: the frontend's own stream
 * lifecycle. A delegated run is started by the backend, so its session had no
 * foreground request at all, every live event about it was rejected, and the
 * pane sat frozen until the turn ended and a status read filled it in.
 *
 * The roster is where the frontend learns a run went working — it is reloaded
 * on `agentRunsChanged`, which the backend emits after stamping the run and
 * BEFORE the request starts, so the registration always precedes the first
 * token event.
 */

const pending = new Map<string, (runs: unknown[]) => void>();
const actualAgentRunsIpc = await import("../ipc/agentRuns");

mock.module("../ipc/agentRuns", () => ({
  ...actualAgentRunsIpc,
  listAgentRuns: (parentSessionId: string) =>
    new Promise((resolve) => {
      pending.set(parentSessionId, resolve as (runs: unknown[]) => void);
    }),
  listenAgentRunsChanged: async () => () => undefined,
}));

const { useAgentRunStore } = await import("./agentRunStore");
const { useSessionRuntimeStore, foregroundRequestForSession } = await import("./sessionRuntimeStore");
const { observeSessionContextPayload, useSessionContextStore, resetSessionContextStoreForTests } =
  await import("./sessionContextStore");

function rosterRow(
  parent: string,
  sessionId: string,
  status: string,
  activeRequestId: string | null,
) {
  return {
    sessionId,
    run: {
      parentSessionId: parent,
      soulId: "CODING",
      ordinal: 1,
      displayName: "CODING 1",
      objective: "objective",
      status,
      correctionRound: 0,
      activeRequestId,
      activeAssistantMessageId: activeRequestId ? `answer-${activeRequestId}` : null,
      lastActivityAt: "2026-09-02T00:00:00Z",
    },
  };
}

async function loadRoster(parent: string, runs: unknown[]) {
  const load = useAgentRunStore.getState().load(parent);
  const resolve = pending.get(parent);
  if (!resolve) throw new Error(`no in-flight load for ${parent}`);
  resolve(runs);
  pending.delete(parent);
  await load;
}

function tokenEvent(sessionId: string, requestId: string, contextSize: number) {
  return {
    current: contextSize,
    max: 200_000,
    context_size: contextSize,
    frontier_cost_usd: 0,
    sessionId,
    requestId,
    live_request: { active: true, tokens: contextSize },
  } as Parameters<typeof observeSessionContextPayload>[0];
}

describe("a delegated run's own live context reaches its pane", () => {
  beforeEach(() => {
    pending.clear();
    useAgentRunStore.setState({ rostersBySession: {} });
    useSessionRuntimeStore.setState({ displayedSessionId: null, bySession: {} });
    resetSessionContextStoreForTests();
  });

  test("an unregistered run's live event is rejected — the bug", () => {
    expect(observeSessionContextPayload(tokenEvent("run-1", "request-1", 82_046))).toBe(false);
    expect(useSessionContextStore.getState().bySession["run-1"]).toBeUndefined();
  });

  test("the roster registers a working run, and then its events land", async () => {
    await loadRoster("parent-1", [rosterRow("parent-1", "run-1", "working", "request-1")]);
    expect(foregroundRequestForSession(useSessionRuntimeStore.getState(), "run-1")).toBe("request-1");

    expect(observeSessionContextPayload(tokenEvent("run-1", "request-1", 82_046))).toBe(true);
    expect(useSessionContextStore.getState().bySession["run-1"]?.data.context_size).toBe(82_046);
  });

  test("a sibling run's pressure still never lands on this run's meter", async () => {
    await loadRoster("parent-1", [
      rosterRow("parent-1", "run-1", "working", "request-1"),
      rosterRow("parent-1", "run-2", "working", "request-2"),
    ]);
    // Each run registers only its own request.
    expect(observeSessionContextPayload(tokenEvent("run-1", "request-2", 999))).toBe(false);
    expect(observeSessionContextPayload(tokenEvent("run-2", "request-2", 500))).toBe(true);
    expect(useSessionContextStore.getState().bySession["run-1"]).toBeUndefined();
    expect(useSessionContextStore.getState().bySession["run-2"]?.data.context_size).toBe(500);
  });

  test("a finished run releases its request", async () => {
    await loadRoster("parent-1", [rosterRow("parent-1", "run-1", "working", "request-1")]);
    await loadRoster("parent-1", [
      rosterRow("parent-1", "run-1", "ready_for_review", null),
    ]);
    expect(foregroundRequestForSession(useSessionRuntimeStore.getState(), "run-1")).toBeNull();
    expect(observeSessionContextPayload(tokenEvent("run-1", "request-1", 1))).toBe(false);
  });

  test("a correction round adopts the new request over the finished one", async () => {
    // The stale-event guard on `applyEvent` would have refused this: it keeps
    // the older foreground request. A roster row is a fresh read, not an event.
    await loadRoster("parent-1", [rosterRow("parent-1", "run-1", "working", "request-1")]);
    await loadRoster("parent-1", [rosterRow("parent-1", "run-1", "correcting", "request-2")]);
    expect(foregroundRequestForSession(useSessionRuntimeStore.getState(), "run-1")).toBe("request-2");
    expect(observeSessionContextPayload(tokenEvent("run-1", "request-2", 42))).toBe(true);
    expect(observeSessionContextPayload(tokenEvent("run-1", "request-1", 7))).toBe(false);
  });

  test("a status row that is not inferring never registers its stale request id", async () => {
    // `activeRequestId` outlives the turn on some terminal rows; the status is
    // what decides whether it names something live.
    await loadRoster("parent-1", [
      rosterRow("parent-1", "run-1", "waiting_for_parent", "request-1"),
    ]);
    expect(foregroundRequestForSession(useSessionRuntimeStore.getState(), "run-1")).toBeNull();
  });
});
