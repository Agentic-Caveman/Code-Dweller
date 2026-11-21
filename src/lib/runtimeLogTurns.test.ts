import { describe, expect, test } from "bun:test";
import { groupIntoTurns, incidentSignature, turnCountsLabel } from "./runtimeLogTurns";
import type { RuntimeActivityItem } from "../ipc/logs";

function activity(overrides: Partial<RuntimeActivityItem> & { id: string }): RuntimeActivityItem {
  return {
    kind: "toolExecution",
    category: "Tools",
    title: "Tool executed: read_file",
    summary: "read_file · Status: success",
    rawEventRefs: [],
    ...overrides,
  } as RuntimeActivityItem;
}

describe("one request is one moment", () => {
  test("activities from the same request become one turn, in time order", () => {
    const turns = groupIntoTurns([
      activity({ id: "c", requestId: "chat-1", startedAt: "2026-08-19T04:00:09Z" }),
      activity({ id: "a", requestId: "chat-1", startedAt: "2026-08-19T04:00:01Z" }),
      activity({ id: "b", requestId: "chat-1", startedAt: "2026-08-19T04:00:04Z" }),
    ]);
    expect(turns).toHaveLength(1);
    expect(turns[0].activities.map((entry) => entry.id)).toEqual(["a", "b", "c"]);
    expect(turns[0].startedAt).toBe("2026-08-19T04:00:01Z");
    expect(turns[0].durationMs).toBe(8000);
    expect(turns[0].standalone).toBe(false);
  });

  test("an activity with no request keeps its own row", () => {
    // Most of these are real app-level events — a model loading, the queue
    // waking — and the rest predate events carrying identity. Sweeping either
    // into somebody else's turn would be tidier and wrong.
    const turns = groupIntoTurns([
      activity({ id: "boot", requestId: null, startedAt: "2026-08-19T04:00:00Z" }),
      activity({ id: "a", requestId: "chat-1", startedAt: "2026-08-19T04:00:01Z" }),
    ]);
    expect(turns).toHaveLength(2);
    expect(turns.find((turn) => turn.standalone)?.activities.map((entry) => entry.id)).toEqual(["boot"]);
  });

  test("separate requests never merge, however alike they look", () => {
    // Two benchmark runs of the same prompt are two turns. The requestId is the
    // only thing that says so.
    const same = { startedAt: "2026-08-19T04:00:01Z", title: "Tool executed: run_command" };
    const turns = groupIntoTurns([
      activity({ id: "a", requestId: "chat-1", ...same }),
      activity({ id: "b", requestId: "chat-2", ...same }),
    ]);
    expect(turns).toHaveLength(2);
  });
});

describe("what the turn says about itself", () => {
  test("the turn takes its severity and its title from what mattered most", () => {
    const [turn] = groupIntoTurns([
      activity({ id: "a", requestId: "chat-1", startedAt: "2026-08-19T04:00:01Z" }),
      activity({
        id: "b",
        requestId: "chat-1",
        kind: "error",
        severity: "error",
        title: "llama-server did not become ready",
        startedAt: "2026-08-19T04:00:02Z",
      }),
    ]);
    expect(turn.severity).toBe("error");
    expect(turn.title).toBe("llama-server did not become ready");
    expect(turn.errorCount).toBe(1);
    expect(turnCountsLabel(turn)).toBe("1 tool · 1 error");
  });

  test("a final answer cannot overwrite an unresolved failure", () => {
    const [turn] = groupIntoTurns([
      activity({ id: "b", requestId: "chat-1", kind: "error", severity: "error", title: "retry" }),
      activity({ id: "c", requestId: "chat-1", kind: "finalAnswer", title: "Final answer" }),
    ]);
    expect(turn.title).toBe("retry");
    expect(turn.outcome).toBe("failed");
    expect(turn.errorCount).toBe(1);
    expect(turn.severity).toBe("error");
    expect(turnCountsLabel(turn)).toBe("1 error · 1 more");
  });

  test("a recovered failure stays in history without poisoning the answered outcome", () => {
    const [turn] = groupIntoTurns([
      activity({
        id: "b",
        requestId: "chat-1",
        severity: "error",
        eventSeverity: "error",
        recoveryOutcome: "recovered",
        title: "Edit failed once",
      }),
      activity({ id: "c", requestId: "chat-1", kind: "finalAnswer", title: "Final answer" }),
      activity({ id: "d", requestId: "chat-1", kind: "requestFinalization", taskOutcome: "completed" }),
    ]);
    expect(turn.title).toBe("Completed");
    expect(turn.outcome).toBe("completed");
    expect(turn.errorCount).toBe(1);
    expect(turn.severity).toBe("info");
    expect(turnCountsLabel(turn)).toBe("1 tool · 1 error · 2 more");
  });

  test("an authoritative completed request is not reported failed by earlier blocked intermediate events", () => {
    const requestId = "chat-27959762-d96f-47dc-9412-131fca54a416";
    const [turn] = groupIntoTurns([
      activity({ id: "switch", requestId, kind: "modelRun", title: "Model switched", startedAt: "2026-11-11T04:52:29-05:00" }),
      activity({ id: "intermediate-final", requestId, kind: "finalAnswer", status: "blocked", eventSeverity: "error", startedAt: "2026-11-11T04:53:25-05:00" }),
      activity({ id: "intermediate-state", requestId, kind: "error", action: "runStatusChanged", status: "blocked", eventSeverity: "error", startedAt: "2026-11-11T04:53:26-05:00" }),
      activity({ id: "tool", requestId, kind: "toolExecution", status: "success", startedAt: "2026-11-11T04:54:39-05:00" }),
      activity({ id: "terminal", requestId, kind: "requestFinalization", taskOutcome: "completed", startedAt: "2026-11-11T04:54:57-05:00" }),
    ]);
    expect(turn.outcome).toBe("completed");
    expect(turn.severity).toBe("info");
    expect(turn.title).toBe("Completed");
    // Older severity labels remain audit evidence, but cannot replace the
    // recorded final result for the entire request.
    expect(turn.errorCount).toBe(2);
  });

  test("unresolved attention still outranks a completed finalization", () => {
    const [turn] = groupIntoTurns([
      activity({ id: "issue", requestId: "x", kind: "error", attentionState: "needs_attention", eventSeverity: "error" }),
      activity({ id: "terminal", requestId: "x", kind: "requestFinalization", taskOutcome: "completed" }),
    ]);
    expect(turn.outcome).toBe("needs_attention");
    expect(turn.severity).toBe("error");
  });

  test("a final response without finalization stays outcome-unknown", () => {
    const [turn] = groupIntoTurns([
      activity({ id: "a", requestId: "chat-1", kind: "finalAnswer", title: "Final answer" }),
    ]);
    expect(turn.title).toBe("Final response");
    expect(turn.outcome).toBe("unknown");
    expect(turn.severity).toBe("info");
  });

  test("a final response cannot hide unresolved failed validation when finalization is missing", () => {
    const [turn] = groupIntoTurns([
      activity({
        id: "a",
        requestId: "chat-1",
        kind: "error",
        eventSeverity: "error",
        recoveryOutcome: "unresolved",
        knownCause: "validation_failed",
        title: "Validation failed",
      }),
      activity({ id: "b", requestId: "chat-1", kind: "finalAnswer", title: "Final answer" }),
    ]);
    expect(turn.title).toBe("Validation failed");
    expect(turn.outcome).toBe("needs_attention");
    expect(turn.severity).toBe("error");
  });

  test("attention and cancellation stay distinct from an answer", () => {
    const [attention] = groupIntoTurns([
      activity({ id: "a", requestId: "attention", recoveryOutcome: "unresolved", attentionState: "needs_attention" }),
      activity({ id: "b", requestId: "attention", kind: "finalAnswer" }),
    ]);
    expect(attention.title).toBe("Needs attention");
    expect(attention.outcome).toBe("needs_attention");
    expect(attention.severity).toBe("error");

    const [cancelled] = groupIntoTurns([
      activity({ id: "c", requestId: "cancelled", kind: "finalAnswer" }),
      activity({ id: "d", requestId: "cancelled", kind: "requestFinalization", taskOutcome: "cancelled" }),
    ]);
    expect(cancelled.title).toBe("Cancelled");
    expect(cancelled.outcome).toBe("cancelled");
    expect(cancelled.severity).toBe("warning");
  });

  test("a turn nobody could time is not a turn that took no time", () => {
    // 41% of the events on disk have no timestamp. Reporting 0 ms would read
    // as instant rather than unknown.
    const [turn] = groupIntoTurns([
      activity({ id: "a", requestId: "chat-1" }),
      activity({ id: "b", requestId: "chat-1" }),
    ]);
    expect(turn.startedAt).toBeNull();
    expect(turn.durationMs).toBeNull();
  });
});

describe("ordering", () => {
  test("newest first, and the untimed sink rather than float", () => {
    const turns = groupIntoTurns([
      activity({ id: "old", requestId: "chat-1", startedAt: "2026-08-19T04:00:00Z" }),
      activity({ id: "none", requestId: "chat-2" }),
      activity({ id: "new", requestId: "chat-3", startedAt: "2026-08-19T05:00:00Z" }),
    ]);
    expect(turns.map((turn) => turn.activities[0].id)).toEqual(["new", "old", "none"]);
  });
});

describe("a storm of the same failure is one incident, not one event", () => {
  const crash = (id: string, pid: number) =>
    activity({
      id,
      requestId: null,
      kind: "error",
      severity: "error",
      title: `llama-server exited unexpectedly (pid=${pid}, code=Some(-1073741819))`,
      startedAt: `2026-08-19T04:0${id.length}:00Z`,
    });

  test("repeats collapse into one group that keeps every one of them", () => {
    const turns = groupIntoTurns([crash("a", 21052), crash("bb", 21331), crash("ccc", 21874)]);
    expect(turns).toHaveLength(1);
    // Grouped, and not one of them lost: the count is the headline and each
    // crash is still there to open.
    expect(turns[0].errorCount).toBe(3);
    expect(turns[0].activities).toHaveLength(3);
    expect(turns[0].standalone).toBe(false);
    expect(turnCountsLabel(turns[0])).toBe("3 errors");
  });

  test("a lone failure is not an incident", () => {
    const turns = groupIntoTurns([crash("a", 21052)]);
    expect(turns[0].standalone).toBe(true);
  });

  test("different failures never share a group", () => {
    const other = activity({
      id: "x",
      requestId: null,
      kind: "error",
      severity: "error",
      title: "inference HTTP 400 Bad Request",
    });
    const turns = groupIntoTurns([crash("a", 1), crash("bb", 2), other]);
    expect(turns).toHaveLength(2);
  });

  test("the signature ignores what varies and keeps what identifies", () => {
    expect(incidentSignature("llama-server exited (pid=21052, code=Some(-1073741819))")).toBe(
      incidentSignature("llama-server exited (pid=21874, code=Some(-1073740791))"),
    );
    expect(incidentSignature("reviewer attempt lost ownership: 8d95764e-2a1f-4c3d-9e8a-1b2c3d4e5f60")).toBe(
      incidentSignature("reviewer attempt lost ownership: aa7e9c91-ebbb-4f21-8a77-9c0d1e2f3a4b"),
    );
    // Different failures stay different.
    expect(incidentSignature("llama-server did not become ready")).not.toBe(
      incidentSignature("inference HTTP 400 Bad Request"),
    );
  });
});
