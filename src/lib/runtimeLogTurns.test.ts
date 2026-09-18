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

  test("a turn that produced an answer says so, even after a failed step", () => {
    const [turn] = groupIntoTurns([
      activity({ id: "b", requestId: "chat-1", kind: "error", severity: "error", title: "retry" }),
      activity({ id: "c", requestId: "chat-1", kind: "finalAnswer", title: "Final answer" }),
    ]);
    expect(turn.title).toBe("Answered");
    // The failure is still counted; it just is not the headline.
    expect(turn.errorCount).toBe(1);
    expect(turn.severity).toBe("error");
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
