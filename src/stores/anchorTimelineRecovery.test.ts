import { describe, expect, test } from "vitest";
import { hydratePersistedAnchorRows, restoreSessionMessage, serializeSessionMessages, type ChatTimelineMessage } from "./chatHistoryStore";
import { normalizeToolTimeline, persistedAnchorToEvent, createTimeline } from "../lib/toolTimeline";
import type { PersistedSegmentAnchor } from "../ipc/segmentAnchors";

const t = (minute: number) => Date.UTC(2026, 10, 13, 3, minute);
const assistant = (id: string, minute: number, requestId?: string): ChatTimelineMessage => ({
  id, role: "assistant", content: "", status: "stopped", createdAt: t(minute), requestId,
});
const anchor = (index: number, minute: number): PersistedSegmentAnchor => ({
  anchorId: `anchor-${index}`, sessionId: "sess-real", requestId: "run-real", runId: "run-real",
  route: "subscription", createdAt: new Date(t(minute)).toISOString(), segmentIndex: index,
  toolCallCount: 1, evidenceRefCount: 1, contextPressureAtCreation: 81,
  triggerReason: "frontier_tool_call_compaction", validationStatus: "valid",
});

describe("durable worker timeline recovery", () => {
  test("Rust-compatible anchor DTO and saved anchor item both survive normalization", () => {
    const { runId: _runId, route: _route, ...oldBackend } = anchor(1, 44);
    expect(persistedAnchorToEvent(oldBackend as PersistedSegmentAnchor)?.kind).toBe("anchor");
    const row = { kind: "anchor" as const, id: "recorded", anchor: {
      status: "recorded" as const, segmentIndex: 1, anchorId: "anchor-1",
    } };
    const restored = normalizeToolTimeline({ ...createTimeline({ messageId: "m", source: "chat" }), items: [row] });
    expect(restored?.items).toEqual([row]);
  });

  test("11 durable anchors render exactly once across rolled assistant segments", () => {
    // Replays the experimental regression: the initial run-turn has no
    // requestId, while multiple later render segments all share one request.
    const messages = [
      assistant("run-turn:run-real", 34),
      assistant("assistant-render-1", 50, "run-real"),
      assistant("assistant-render-2", 57, "run-real"),
      assistant("assistant-render-3", 59, "run-real"),
    ];
    const records = [anchor(1, 43), anchor(2, 46), anchor(3, 48), anchor(4, 49),
      anchor(5, 51), anchor(6, 53), anchor(7, 56), anchor(8, 57),
      anchor(9, 58), anchor(10, 59), anchor(11, 59)];
    const recovered = hydratePersistedAnchorRows(messages, records, "sess-real");
    const rows = recovered.map((message) => message.toolTimeline?.items.filter((item) => item.kind === "anchor") ?? []);
    expect(rows.map((group) => group.length)).toEqual([4, 3, 2, 2]);
    expect(rows.flatMap((group) => group.map((item) => item.kind === "anchor" && item.anchor.anchorId)))
      .toEqual(records.map((record) => record.anchorId));
    const reopened = hydratePersistedAnchorRows(recovered.map(restoreSessionMessage), records, "sess-real");
    expect(reopened.flatMap((message) => message.toolTimeline?.items.filter((item) => item.kind === "anchor") ?? []))
      .toHaveLength(11);
    expect(hydratePersistedAnchorRows(reopened, [{ ...anchor(1, 43), sessionId: "another" }], "sess-real"))
      .toEqual(reopened);
  });

  test("legacy stopped reasoning-only segment restores exact progress while respecting existing rows", () => {
    const original = { ...assistant("assistant-render-stopped", 59, "run-real"),
      reasoningContent: "**Reviewing document diff**\n**Verifying document line count**",
    };
    const saved = serializeSessionMessages([original])[0]!;
    const recovered = restoreSessionMessage(saved);
    expect(recovered.toolTimeline?.items).toMatchObject([{
      kind: "reasoning", content: original.reasoningContent,
    }]);
    const restoredAgain = restoreSessionMessage(serializeSessionMessages([recovered])[0]!);
    expect(restoredAgain.toolTimeline?.items.filter((item) => item.kind === "reasoning")).toHaveLength(1);
  });
});
