import { describe, expect, test, beforeEach } from "bun:test";
import type { ExecutionEvent } from "../src/ipc/executionStream";
import {
  RING_BUFFER_CAP,
  normalizeEvent,
  retainSessionEvents,
  tokenCountIdentityKey,
  useViewportSessionEventStore,
  viewportEventsForSession,
} from "../src/stores/viewportSessionEventStore";

function evt(
  type: string,
  fields: Record<string, unknown> = {},
): ExecutionEvent {
  return { type, ...fields } as ExecutionEvent;
}

describe("tokenCountIdentityKey", () => {
  test("prefers requestId over hostMessageId and taskId", () => {
    expect(
      tokenCountIdentityKey({
        requestId: "r1",
        hostMessageId: "h1",
      }),
    ).toBe("request:r1");
  });

  test("falls back to hostMessage then session", () => {
    expect(
      tokenCountIdentityKey({
        requestId: null,
        hostMessageId: "h1",
      }),
    ).toBe("hostMessage:h1");
    expect(
      tokenCountIdentityKey({
        requestId: null,
        hostMessageId: null,
      }),
    ).toBe("session");
  });
});

describe("retainSessionEvents", () => {
  test("replaces prior compatible tokenCount and keeps other lanes append-only", () => {
    let events = retainSessionEvents(
      [],
      normalizeEvent(evt("lifecycle", { phase: "start" }), 1),
    );
    events = retainSessionEvents(
      events,
      normalizeEvent(evt("tokenCount", { requestId: "req-a", current: 10 }), 2),
    );
    events = retainSessionEvents(
      events,
      normalizeEvent(evt("permission", { action: "ask" }), 3),
    );
    events = retainSessionEvents(
      events,
      normalizeEvent(evt("tokenCount", { requestId: "req-a", current: 99 }), 4),
    );
    events = retainSessionEvents(
      events,
      normalizeEvent(evt("tool", { name: "search" }), 5),
    );
    events = retainSessionEvents(
      events,
      normalizeEvent(evt("tokenCount", { requestId: "req-b", current: 1 }), 6),
    );

    const tokenCounts = events.filter((e) => e.type === "tokenCount");
    expect(tokenCounts).toHaveLength(2);
    expect(tokenCounts.find((e) => e.requestId === "req-a")?.event.current).toBe(99);
    expect(tokenCounts.find((e) => e.requestId === "req-b")?.event.current).toBe(1);
    expect(events.map((e) => e.type)).toEqual([
      "lifecycle",
      "tokenCount",
      "permission",
      "tool",
      "tokenCount",
    ]);
  });

  test("does not broadly filter visibleText, reasoning, or reasoningStep", () => {
    let events: ReturnType<typeof normalizeEvent>[] = [];
    for (const type of ["visibleText", "reasoning", "reasoningStep", "visibleText"]) {
      events = retainSessionEvents(events, normalizeEvent(evt(type, { text: type }), Date.now()));
    }
    expect(events.map((e) => e.type)).toEqual([
      "visibleText",
      "reasoning",
      "reasoningStep",
      "visibleText",
    ]);
  });
});

describe("viewportSessionEventStore stress", () => {
  beforeEach(() => {
    useViewportSessionEventStore.setState({ eventsBySession: {}, subscribed: false });
  });

  test("keeps viewport events and token snapshots isolated by session", () => {
    const store = useViewportSessionEventStore.getState();
    store.ingestEvent(evt("tokenCount", { sessionId: "session-a", requestId: "a", current: 1 }), 1);
    store.ingestEvent(evt("tokenCount", { sessionId: "session-b", requestId: "b", current: 2 }), 2);
    expect(viewportEventsForSession(useViewportSessionEventStore.getState(), "session-a").map((event) => event.sessionId)).toEqual(["session-a"]);
    expect(viewportEventsForSession(useViewportSessionEventStore.getState(), "session-b").map((event) => event.sessionId)).toEqual(["session-b"]);
    expect(viewportEventsForSession(useViewportSessionEventStore.getState(), "session-a")[0]?.event.current).toBe(1);
  });

  test("500+ tokenCount updates mixed with meaningful events retain latest per identity, preserve history, and stay capped", () => {
    const store = useViewportSessionEventStore.getState();
    const requestA = "request-a";
    const requestB = "request-b";

    // Seed lifecycle / meaningful history before the churn storm.
    store.ingestEvent(evt("lifecycle", { phase: "session_start" }), 1);
    store.ingestEvent(evt("permission", { action: "grant", tool: "fs" }), 2);
    store.ingestEvent(evt("task", { taskId: "task-1", status: "queued" }), 3);
    store.ingestEvent(evt("tool", { name: "read_file" }), 4);
    store.ingestEvent(evt("failure", { code: "soft" }), 5);
    store.ingestEvent(evt("visibleText", { text: "hello" }), 6);
    store.ingestEvent(evt("reasoning", { text: "think" }), 7);
    store.ingestEvent(evt("reasoningStep", { step: 1 }), 8);

    const TOKEN_UPDATES = 520;
    for (let i = 0; i < TOKEN_UPDATES; i++) {
      const requestId = i % 2 === 0 ? requestA : requestB;
      store.ingestEvent(
        evt("tokenCount", { requestId, current: i, max: 200_000 }),
        100 + i,
      );
      // Interleave a few more meaningful events so they must survive churn.
      if (i === 100) {
        store.ingestEvent(evt("lifecycle", { phase: "mid" }), 100 + i + 0.1);
      }
      if (i === 250) {
        store.ingestEvent(evt("permission", { action: "deny" }), 100 + i + 0.1);
      }
      if (i === 400) {
        store.ingestEvent(evt("task", { taskId: "task-2", status: "active" }), 100 + i + 0.1);
      }
      if (i === 450) {
        store.ingestEvent(evt("failure", { code: "hard" }), 100 + i + 0.1);
      }
      if (i === 500) {
        store.ingestEvent(evt("tool", { name: "write_file" }), 100 + i + 0.1);
      }
    }

    const events = viewportEventsForSession(useViewportSessionEventStore.getState(), null);
    // Coalescing keeps far fewer than 520 token updates; hard cap still applies.
    expect(events.length).toBeLessThanOrEqual(RING_BUFFER_CAP);
    // Without coalescing this would be 500+ entries of almost pure tokenCount churn.
    expect(events.length).toBeLessThan(40);

    const tokenCounts = events.filter((e) => e.type === "tokenCount");
    // One latest snapshot per request identity — not 520 entries.
    expect(tokenCounts.length).toBe(2);
    const latestA = tokenCounts.find((e) => e.requestId === requestA);
    const latestB = tokenCounts.find((e) => e.requestId === requestB);
    expect(latestA?.event.current).toBe(TOKEN_UPDATES - 2); // last even index 518
    expect(latestB?.event.current).toBe(TOKEN_UPDATES - 1); // last odd index 519

    // Meaningful events preserved: token churn must not evict lifecycle history.
    const types = new Set(events.map((e) => e.type));
    expect(types.has("lifecycle")).toBe(true);
    expect(types.has("permission")).toBe(true);
    expect(types.has("task")).toBe(true);
    expect(types.has("tool")).toBe(true);
    expect(types.has("failure")).toBe(true);
    expect(types.has("visibleText")).toBe(true);
    expect(types.has("reasoning")).toBe(true);
    expect(types.has("reasoningStep")).toBe(true);

    expect(events.some((e) => e.type === "lifecycle" && e.event.phase === "session_start")).toBe(
      true,
    );
    expect(events.some((e) => e.type === "lifecycle" && e.event.phase === "mid")).toBe(true);
    expect(events.some((e) => e.type === "permission" && e.event.action === "deny")).toBe(true);
    expect(events.some((e) => e.type === "task" && e.event.taskId === "task-2")).toBe(true);
    expect(events.some((e) => e.type === "failure" && e.event.code === "hard")).toBe(true);
    expect(events.some((e) => e.type === "tool" && e.event.name === "write_file")).toBe(true);
  });

  test("ring buffer cap still drops oldest non-token events when exceeded", () => {
    const store = useViewportSessionEventStore.getState();
    for (let i = 0; i < RING_BUFFER_CAP + 25; i++) {
      store.ingestEvent(evt("lifecycle", { phase: `p-${i}`, seq: i }), i);
    }
    const events = viewportEventsForSession(useViewportSessionEventStore.getState(), null);
    expect(events.length).toBe(RING_BUFFER_CAP);
    expect(events[0]?.event.seq).toBe(25);
    expect(events[events.length - 1]?.event.seq).toBe(RING_BUFFER_CAP + 24);
  });
});
