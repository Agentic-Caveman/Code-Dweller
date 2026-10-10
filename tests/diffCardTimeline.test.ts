import { describe, expect, test } from "bun:test";
import type { ExecutionEvent } from "../src/ipc/executionStream";
import {
  applyDiffCardEvent,
  createTimeline,
  normalizeDiffCardEvent,
  normalizeToolTimeline,
  type ToolTimelineHost,
} from "../src/lib/toolTimeline";

const HOST: ToolTimelineHost = { messageId: "m1", source: "code" };

function codeWritten(codeModeEvent: string, payload: Record<string, unknown>): ExecutionEvent {
  return { type: "codeWritten", codeModeEvent, payload } as unknown as ExecutionEvent;
}

describe("diff-card timeline reducers", () => {
  test("decodes the code-mode diff lifecycle events, ignores accepted + unrelated", () => {
    expect(normalizeDiffCardEvent(codeWritten("codeModePendingDiff", { path: "a.ts", added: 3, removed: 1 }))).toEqual({
      path: "a.ts",
      lifecycle: "pending",
      added: 3,
      removed: 1,
    });
    expect(normalizeDiffCardEvent(codeWritten("codeModeDiffApplied", { path: "a.ts" }))?.lifecycle).toBe("applied");
    // Turn provenance is carried through for turn-correct correlation.
    expect(
      normalizeDiffCardEvent(codeWritten("codeModePendingDiff", { path: "a.ts", hostMessageId: "m7" }))?.hostMessageId,
    ).toBe("m7");
    expect(
      normalizeDiffCardEvent(codeWritten("codeModeDiffApplied", { path: "a.ts", turnId: "m9" }))?.hostMessageId,
    ).toBe("m9");
    expect(normalizeDiffCardEvent(codeWritten("codeModeDiffUndone", { path: "a.ts" }))?.lifecycle).toBe("undone");
    expect(normalizeDiffCardEvent(codeWritten("codeModeDiffRejected", { path: "a.ts" }))?.lifecycle).toBe("rejected");
    // Accepted is redundant with applied; git events are not diff cards.
    expect(normalizeDiffCardEvent(codeWritten("codeModeDiffAccepted", { path: "a.ts" }))).toBeNull();
    expect(normalizeDiffCardEvent(codeWritten("codeModeGitStatus", { path: "a.ts" }))).toBeNull();
  });

  test("uses authoritative envelope correlation when payload only carries diff data", () => {
    const event = {
      type: "codeWritten",
      codeModeEvent: "codeModeDiffApplied",
      sessionId: "session-7",
      requestId: "request-7",
      hostMessageId: "assistant-7",
      evidenceId: "evidence-7",
      payload: { path: "src/main.ts", added: 8, removed: 3, coverage: "tracked" },
    } as unknown as ExecutionEvent;

    expect(normalizeDiffCardEvent(event)).toEqual({
      path: "src/main.ts",
      lifecycle: "applied",
      added: 8,
      removed: 3,
      hostMessageId: "assistant-7",
      evidenceId: "evidence-7",
      coverage: "tracked",
    });
  });

  test("upserts one card per path, mutating lifecycle in place", () => {
    let timeline = createTimeline(HOST);
    timeline = applyDiffCardEvent(timeline, { path: "a.ts", lifecycle: "pending", added: 3, removed: 1 });
    timeline = applyDiffCardEvent(timeline, { path: "b.ts", lifecycle: "applied", added: 2, removed: 0 });
    timeline = applyDiffCardEvent(timeline, { path: "a.ts", lifecycle: "applied" });

    const cards = timeline.items.filter((item) => item.kind === "diffCard");
    expect(cards).toHaveLength(2);
    const a = cards.find((c) => c.kind === "diffCard" && c.path === "a.ts");
    expect(a?.kind === "diffCard" && a.lifecycle).toBe("applied");
    // Counts carry forward when a later event omits them.
    expect(a?.kind === "diffCard" && a.added).toBe(3);
  });

  test("normalizeToolTimeline preserves valid diff cards and drops malformed ones", () => {
    const restored = normalizeToolTimeline({
      schemaVersion: 1,
      host: HOST,
      items: [
        { kind: "diffCard", id: "d1", path: "a.ts", added: 1, removed: 0, lifecycle: "pending" },
        { kind: "diffCard", id: "d2", path: "", added: 0, removed: 0, lifecycle: "pending" },
        { kind: "diffCard", id: "d3", path: "b.ts", added: 0, removed: 0, lifecycle: "bogus" },
      ],
    });
    const cards = restored?.items.filter((item) => item.kind === "diffCard") ?? [];
    expect(cards).toHaveLength(1);
    expect(cards[0]?.kind === "diffCard" && cards[0].path).toBe("a.ts");
  });
});
