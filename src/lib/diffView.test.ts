import { describe, expect, test } from "vitest";
import { appliedDiffsForView, diffViewStats, DIFF_VIEWS } from "./diffView";

describe("diff view source truth", () => {
  test("offers all seven user-selectable scopes", () => {
    expect(DIFF_VIEWS.map((view) => view.value)).toEqual([
      "uncommitted", "last_turn", "session", "unstaged", "staged", "committed", "branch",
    ]);
  });
  test("last turn groups by turn ID without merging older or missing-ID edits", () => {
    const edits = [
      { turnId: "one", appliedAt: "1", added: 4, removed: 1 },
      { turnId: "two", appliedAt: "2", added: 5, removed: 2 },
      { turnId: "two", appliedAt: "3", added: 7, removed: 3 },
    ];
    expect(appliedDiffsForView(edits, "last_turn")).toEqual(edits.slice(1));
    expect(diffViewStats("last_turn", edits, [])).toEqual({ added: 12, removed: 5 });
    expect(diffViewStats("session", edits, [])).toEqual({ added: 16, removed: 6 });
    expect(diffViewStats("staged", edits, [{ addedLines: 2, removedLines: 9 }])).toEqual({ added: 2, removed: 9 });
  });
});
