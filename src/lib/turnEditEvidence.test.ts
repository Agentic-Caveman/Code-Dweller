import { describe, expect, test } from "vitest";
import type { TurnEditDiffPage, TurnUndoResult } from "../ipc/codeMode";
import {
  applyEvidencePage,
  beginEvidencePage,
  diffCardBodySource,
  EVIDENCE_DIFF_MAX_PAGES,
  emptyEvidenceBody,
  executeTurnUndo,
  hasMoreEvidence,
  matchLiveStagedDiff,
  planTurnUndo,
  presentTurnUndo,
  summarizeTurnUndo,
  undoBlockReason,
  type DiffCardItem,
} from "./turnEditEvidence";

function card(overrides: Partial<DiffCardItem> & { path: string }): DiffCardItem {
  return {
    kind: "diffCard",
    id: `d-${overrides.path}`,
    added: 4,
    removed: 1,
    lifecycle: "applied",
    ...overrides,
  } as DiffCardItem;
}

function page(overrides: Partial<TurnEditDiffPage> = {}): TurnEditDiffPage {
  return {
    evidenceId: "ev-1",
    path: "src/a.ts",
    diff: "",
    returnedBytes: 0,
    totalBytes: 0,
    complete: true,
    nextCursor: null,
    coverage: "tracked",
    ...overrides,
  };
}

describe("a live same-path diff is not a historical card's staging", () => {
  test("a card that already left `pending` never reads the live diff again", () => {
    const stagedLater = {
      path: "src/a.ts",
      oldContent: "v2",
      newContent: "v3",
      added: 9,
      removed: 1,
      registeredAt: "2026-09-25T00:00:00Z",
      turnId: "turn-b",
    };
    // The old lookup was `pendingDiffs.find(d => d.path === item.path)`, so
    // turn B's staging became turn A's body the moment B touched the file.
    expect(matchLiveStagedDiff("src/a.ts", "applied", "turn-a", [stagedLater])).toBeNull();
    expect(matchLiveStagedDiff("src/a.ts", "undone", "turn-a", [stagedLater])).toBeNull();
    expect(matchLiveStagedDiff("src/a.ts", "rejected", "turn-a", [stagedLater])).toBeNull();
  });

  test("a still-pending card only accepts its own turn's staging", () => {
    const own = { path: "src/a.ts", oldContent: "v1", newContent: "v2", added: 4, removed: 1, registeredAt: "t", turnId: "turn-a" };
    const other = { path: "src/a.ts", oldContent: "v2", newContent: "v3", added: 1, removed: 1, registeredAt: "t", turnId: "turn-b" };
    expect(matchLiveStagedDiff("src/a.ts", "pending", "turn-a", [own, other])).toBe(own);
    // Turn B's tagged staging is not this card's, so it is not borrowed.
    expect(matchLiveStagedDiff("src/a.ts", "pending", "turn-a", [other])).toBeNull();
  });

  test("a diff with no turn provenance is still usable staging", () => {
    const untagged = { path: "src/a.ts", oldContent: "v1", newContent: "v2", added: 4, removed: 1, registeredAt: "t" };
    expect(matchLiveStagedDiff("src/a.ts", "pending", null, [untagged])).toBe(untagged);
  });
});

describe("the historical body is evidence, or nothing", () => {
  test("staging is the only live body; everything else is evidence or an honest gap", () => {
    const live = { path: "src/a.ts", oldContent: "", newContent: "", added: 1, removed: 1, registeredAt: "t" };
    expect(diffCardBodySource({ lifecycle: "pending", evidenceId: "ev-1", liveStaged: live })).toBe("staged");
    expect(diffCardBodySource({ lifecycle: "applied", evidenceId: "ev-1", liveStaged: null })).toBe("evidence");
    // A legacy card with no evidence has no honest body — and no right to the
    // current same-path diff, which is what it used to silently borrow.
    expect(diffCardBodySource({ lifecycle: "applied", liveStaged: null })).toBe("unavailable");
    expect(diffCardBodySource({ lifecycle: "rejected", liveStaged: null })).toBe("unavailable");
  });
});

describe("evidence pages accumulate until the backend says the diff is done", () => {
  test("pages join as one body and keep the cursor for the next request", () => {
    const first = applyEvidencePage(
      beginEvidencePage(emptyEvidenceBody(), true),
      page({ diff: "one\n", nextCursor: "3", complete: false, returnedBytes: 3, totalBytes: 9 }),
    );
    expect(hasMoreEvidence(first)).toBe(true);

    const second = applyEvidencePage(
      beginEvidencePage(first, false),
      page({ diff: "two\n", nextCursor: "6", complete: false, returnedBytes: 3, totalBytes: 9 }),
    );
    expect(second.text).toBe("one\ntwo\n");
    expect(hasMoreEvidence(second)).toBe(true);

    const last = applyEvidencePage(
      beginEvidencePage(second, false),
      page({ diff: "end\n", nextCursor: null, complete: true, returnedBytes: 4, totalBytes: 10 }),
    );
    expect(hasMoreEvidence(last)).toBe(false);
    expect(last.capped).toBe(false);
  });

  test("a cursor that never stops is bounded, and says the body is a prefix", () => {
    let state = emptyEvidenceBody();
    for (let index = 0; index < EVIDENCE_DIFF_MAX_PAGES; index += 1) {
      state = applyEvidencePage(state, page({ diff: "x", nextCursor: "1", complete: false, totalBytes: 1e6 }));
    }
    expect(state.capped).toBe(true);
    expect(state.complete).toBe(false);
    expect(hasMoreEvidence(state)).toBe(false);
  });

  test("the page's coverage is the authority, not the card's", () => {
    const untracked = applyEvidencePage(
      emptyEvidenceBody(),
      page({ diff: "", coverage: "untracked_mutation", complete: true }),
    );
    expect(untracked.coverage).toBe("untracked_mutation");
  });
});

describe("Undo is planned from the turn's evidence, not from the live stores", () => {
  test("every file in one turn collapses to one Undo command", () => {
    const plan = planTurnUndo([
      card({ path: "src/a.ts", evidenceId: "ev-1", coverage: "tracked" }),
      card({ path: "src/b.ts", evidenceId: "ev-1", coverage: "tracked" }),
    ]);
    expect(plan.evidenceIds).toEqual(["ev-1"]);
    expect(plan.undoable).toBe(true);
    expect(plan.blocked).toEqual([]);
  });

  test("coverage that cannot prove an exact inverse blocks Undo and explains why", () => {
    const plan = planTurnUndo([
      card({ path: "src/c.ts", evidenceId: "ev-2", coverage: "untracked_mutation" }),
      card({ path: "src/d.ts", evidenceId: "ev-2", coverage: "unsupported" }),
    ]);
    expect(plan.evidenceIds).toEqual([]);
    expect(plan.undoable).toBe(false);
    expect(plan.blocked.map((entry) => entry.reason)).toEqual(["untracked_mutation", "unsupported"]);
  });

  test("current untracked coverage outranks a missing evidence id", () => {
    const current = card({
      path: "_tmp_check.js",
      evidenceId: undefined,
      coverage: "untracked_mutation",
      lifecycle: "applied",
    });
    expect(undoBlockReason(current)).toBe("untracked_mutation");
    expect(planTurnUndo([current]).blocked[0].reason).toBe("untracked_mutation");
  });

  test("a card with no evidence cannot be undone exactly, terminal or not", () => {
    expect(undoBlockReason(card({ path: "src/legacy.ts" }))).toBe("missing_evidence");
    const terminal = planTurnUndo([card({ path: "src/legacy.ts", lifecycle: "applied" })]);
    expect(terminal.undoable).toBe(false);
    expect(terminal.blocked[0].reason).toBe("missing_evidence");
  });

  test("pending-only staging keeps the real per-path reject", () => {
    const plan = planTurnUndo([card({ path: "src/staged.ts", lifecycle: "pending" })]);
    expect(plan.evidenceIds).toEqual([]);
    expect(plan.stagedPaths).toEqual(["src/staged.ts"]);
    expect(plan.undoable).toBe(true);
  });
});

describe("running a turn Undo issues one evidence command and one refresh", () => {
  function recorder(results: TurnUndoResult[]) {
    const undoCalls: string[] = [];
    const rejects: string[] = [];
    const refreshes: number[] = [];
    let next = 0;
    return {
      undoCalls,
      rejects,
      refreshes,
      deps: {
        undoTurn: async (evidenceId: string) => {
          undoCalls.push(evidenceId);
          return results[next++];
        },
        rejectStaged: async (path: string) => {
          rejects.push(path);
        },
        refresh: async () => {
          refreshes.push(Date.now());
        },
      },
    };
  }

  test("a tracked turn is one command, not one per file", async () => {
    const plan = planTurnUndo([
      card({ path: "src/a.ts", evidenceId: "ev-1" }),
      card({ path: "src/b.ts", evidenceId: "ev-1" }),
      card({ path: "src/c.ts", evidenceId: "ev-1" }),
    ]);
    const spy = recorder([{ evidenceId: "ev-1", status: "undone", restoredPaths: ["src/a.ts", "src/b.ts", "src/c.ts"] }]);
    const run = await executeTurnUndo(plan, spy.deps);
    expect(spy.undoCalls).toEqual(["ev-1"]);
    expect(spy.rejects).toEqual([]);
    expect(spy.refreshes).toHaveLength(1);
    expect(run.undoCommands).toBe(1);
    expect(run.presentation?.tone).toBe("success");
  });

  test("unsupported coverage issues nothing at all", async () => {
    const plan = planTurnUndo([card({ path: "src/c.ts", evidenceId: "ev-2", coverage: "unsupported" })]);
    const spy = recorder([]);
    const run = await executeTurnUndo(plan, spy.deps);
    expect(spy.undoCalls).toEqual([]);
    expect(spy.refreshes).toEqual([]);
    expect(run.undoCommands).toBe(0);
    expect(run.refreshed).toBe(false);
  });

  test("staged-only turns still reject per path and refresh once", async () => {
    const plan = planTurnUndo([
      card({ path: "src/staged.ts", lifecycle: "pending" }),
      card({ path: "src/other.ts", lifecycle: "pending" }),
    ]);
    const spy = recorder([]);
    const run = await executeTurnUndo(plan, spy.deps);
    expect(spy.undoCalls).toEqual([]);
    expect(spy.rejects).toEqual(["src/staged.ts", "src/other.ts"]);
    expect(spy.refreshes).toHaveLength(1);
    expect(run.rejects).toBe(2);
  });
});

describe("Undo results are reported as what actually happened", () => {
  test("undone and alreadyUndone are successes", () => {
    expect(presentTurnUndo({ evidenceId: "ev-1", status: "undone", restoredPaths: ["src/a.ts"] })).toMatchObject({
      tone: "success",
      succeeded: true,
      details: ["src/a.ts"],
    });
    expect(presentTurnUndo({ evidenceId: "ev-1", status: "alreadyUndone" }).tone).toBe("success");
  });

  test("a conflict is a conflict, and it names the files", () => {
    const presentation = presentTurnUndo({
      evidenceId: "ev-1",
      status: "conflict",
      unrestoredPaths: ["src/a.ts"],
      conflicts: [
        { path: "src/a.ts", expectedSha256: "aa", actualSha256: "bb", expectedExisted: true, actualExisted: true, reason: "diverged" },
      ],
    });
    expect(presentation.tone).toBe("conflict");
    expect(presentation.succeeded).toBe(false);
    expect(presentation.details).toContain("src/a.ts");
    expect(presentation.headline).not.toMatch(/undone/i);
  });

  test("a partial undo reports restored, unrestored and the recovery id", () => {
    const presentation = presentTurnUndo({
      evidenceId: "ev-1",
      status: "partialUndo",
      restoredPaths: ["src/a.ts"],
      unrestoredPaths: ["src/b.ts"],
      recoveryId: "rec-77",
    });
    expect(presentation.tone).toBe("partial");
    expect(presentation.succeeded).toBe(false);
    expect(presentation.details).toEqual([
      "Restored: src/a.ts",
      "Not restored: src/b.ts",
      "Recovery id: rec-77",
    ]);
    expect(presentation.headline).not.toMatch(/fully|complete/i);
  });

  test("unsupported and notFound are not successes either", () => {
    expect(presentTurnUndo({ evidenceId: "ev-1", status: "unsupported" }).succeeded).toBe(false);
    expect(presentTurnUndo({ evidenceId: "ev-1", status: "notFound" })).toMatchObject({
      tone: "notFound",
      succeeded: false,
    });
  });

  test("a turn with one conflict and one clean undo is not a success", () => {
    const summary = summarizeTurnUndo([
      { evidenceId: "ev-1", status: "undone", restoredPaths: ["src/a.ts"] },
      { evidenceId: "ev-2", status: "conflict", conflicts: [{ path: "src/b.ts", expectedSha256: "a", actualSha256: "b", expectedExisted: true, actualExisted: true, reason: "diverged" }] },
    ]);
    expect(summary?.tone).toBe("conflict");
    expect(summary?.succeeded).toBe(false);
    expect(summary?.details).toContain("src/b.ts");
  });
});
