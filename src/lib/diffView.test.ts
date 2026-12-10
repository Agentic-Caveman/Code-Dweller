import { describe, expect, test } from "vitest";
import { appliedDiffsForView, diffViewStats, DIFF_VIEWS } from "./diffView";
import { latestTurnReview, turnReviewTarget } from "./diffReview";
import type { ToolTimeline } from "./toolTimeline";
import type { ChatTimelineMessage } from "../stores/chatHistoryStore";

describe("diff view source truth", () => {
  test("offers all seven user-selectable scopes", () => {
    expect(DIFF_VIEWS.map((view) => view.value)).toEqual([
      "uncommitted", "last_turn", "session", "unstaged", "staged", "committed", "branch",
    ]);
  });
  test("cumulative ledger never serves as a last-turn baseline", () => {
    const edits = [{ turnId: "two", appliedAt: "3", added: 163, removed: 0 }];
    const timeline: ToolTimeline = {
      schemaVersion: 1, host: { messageId: "two", source: "chat", requestId: "req-two" },
      items: [{ kind: "diffCard", id: "d2", path: "calendar.html", added: 1, removed: 2, lifecycle: "applied", evidenceId: "ev-two", coverage: "tracked" }],
    };
    const target = turnReviewTarget(timeline);
    expect(appliedDiffsForView(edits, "last_turn")).toEqual([]);
    expect(diffViewStats("last_turn", edits, [], target)).toEqual({ added: 1, removed: 2 });
    expect(diffViewStats("review", edits, [], target)).toEqual({ added: 1, removed: 2 });
    expect(diffViewStats("session", edits, [])).toEqual({ added: 163, removed: 0 });
    expect(diffViewStats("staged", edits, [{ addedLines: 2, removedLines: 9 }])).toEqual({ added: 2, removed: 9 });
    expect(diffViewStats("last_turn", edits, [])).toEqual({ added: 0, removed: 0 });
    const messages: ChatTimelineMessage[] = [
      { id: "two", role: "assistant", content: "edited", status: "ready", toolTimeline: timeline },
      { id: "three", role: "assistant", content: "no edits", status: "ready" },
    ];
    expect(latestTurnReview(messages.slice(0, 1))).toEqual(target);
    expect(latestTurnReview(messages)).toBeNull();
  });
});
