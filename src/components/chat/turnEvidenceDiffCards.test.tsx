import { describe, expect, test } from "vitest";
import { createElement, type ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { readFileSync } from "node:fs";
import type { AppliedDiff, PendingDiff, TurnEditDiffPage } from "../../ipc/codeMode";
import type { ToolTimeline } from "../../lib/toolTimeline";
import { ChatHistoryStoreProvider } from "../../stores/chatHistoryContext";
import { CodeModeStoreProvider } from "../../stores/codeModeContext";
import { chatHistoryStoreForSessionId } from "../../stores/chatHistoryStore";
import { codeModeStoreForSessionId } from "../../stores/codeModeStore";
import { DiffTimelineCard } from "./DiffTimelineCard";
import { TurnDiffCards } from "./ToolTimelineBlock";

const SESSION = "turn-evidence-card-test";

let renderCount = 0;

/** A render harness: a fresh session surface with whatever live state the test
 *  wants, and nothing else. The transcript cards must be correct with the
 *  stores empty, so the default is empty. */
function render(
  ui: ReactNode,
  live: { pendingDiffs?: PendingDiff[]; appliedDiffs?: AppliedDiff[] } = {},
) {
  renderCount += 1;
  // Session ownership is process-wide, so each render gets its own session.
  const sessionId = `${SESSION}-${renderCount}`;
  const chat = chatHistoryStoreForSessionId(sessionId);
  const codeMode = codeModeStoreForSessionId(sessionId);
  codeMode.setState({
    sessionId,
    pendingDiffs: live.pendingDiffs ?? [],
    appliedDiffs: live.appliedDiffs ?? [],
  });
  return renderToStaticMarkup(
    createElement(
      ChatHistoryStoreProvider,
      { store: chat },
      createElement(CodeModeStoreProvider, { store: codeMode }, ui),
    ),
  );
}

const HISTORICAL_DIFF = [
  "diff --git a/src/a.ts b/src/a.ts",
  "--- a/src/a.ts",
  "+++ b/src/a.ts",
  "@@ -1,2 +1,2 @@",
  " const base = 1;",
  "-STALE_TURN_BODY",
  "+HISTORICAL_TURN_BODY",
  "",
].join("\n");

function evidencePage(overrides: Partial<TurnEditDiffPage> = {}): TurnEditDiffPage {
  return {
    evidenceId: "ev-1",
    path: "src/a.ts",
    diff: HISTORICAL_DIFF,
    returnedBytes: HISTORICAL_DIFF.length,
    totalBytes: HISTORICAL_DIFF.length,
    complete: true,
    nextCursor: null,
    coverage: "tracked",
    ...overrides,
  };
}

const HISTORICAL_CARD = {
  kind: "diffCard" as const,
  id: "d1",
  path: "src/a.ts",
  added: 1,
  removed: 1,
  lifecycle: "applied" as const,
  evidenceId: "ev-1",
  coverage: "tracked" as const,
};

describe("a historical card body comes from the turn's own evidence", () => {
  test("renders from evidence with the live stores completely empty", () => {
    const markup = render(
      createElement(DiffTimelineCard, { item: HISTORICAL_CARD, defaultOpen: true, initialEvidencePage: evidencePage() }),
    );
    expect(markup).toContain('data-diff-card-state="evidence"');
    expect(markup).toContain('data-diff-card-evidence-body="true"');
    expect(markup).toContain("HISTORICAL_TURN_BODY");
    expect(markup).not.toContain("Loading historical evidence");
  });

  test("a later live edit to the same path cannot replace the old card's body", () => {
    // Everything the old implementation read: a current applied entry and a
    // current staged diff for the very same path, both holding later content.
    const laterPending: PendingDiff = {
      path: "src/a.ts",
      oldContent: "const base = 1;\nHISTORICAL_TURN_BODY\n",
      newContent: "const base = 1;\nHISTORICAL_TURN_BODY\nconst LATER_TURN_WINS = 3;\n",
      added: 99,
      removed: 0,
      registeredAt: "2026-09-25T01:00:00Z",
      turnId: "turn-b",
    };
    const laterApplied: AppliedDiff = {
      path: "src/a.ts",
      snapshotPath: "snap:turn-b",
      added: 99,
      removed: 0,
      turnId: "turn-b",
      appliedAt: "2026-09-25T01:00:01Z",
      existed: true,
    };
    const markup = render(
      createElement(DiffTimelineCard, { item: HISTORICAL_CARD, turnId: "turn-a", defaultOpen: true, initialEvidencePage: evidencePage() }),
      { pendingDiffs: [laterPending], appliedDiffs: [laterApplied] },
    );
    // The historical turn's diff is still what the card shows...
    expect(markup).toContain("HISTORICAL_TURN_BODY");
    // ...the later turn's content is nowhere in it...
    expect(markup).not.toContain("LATER_TURN_WINS");
    // ...and the header counts the card's own record, not the live store's.
    expect(markup).not.toContain("+99");
    expect(markup).toContain("+1");
  });

  test("an unopened card fetches nothing, so a transcript stays cheap", () => {
    const markup = render(createElement(DiffTimelineCard, { item: HISTORICAL_CARD }));
    expect(markup).not.toContain('data-diff-card-evidence-body="true"');
    expect(markup).toContain('class="w-full min-w-0');
  });
});

describe("a card with no evidence says so instead of borrowing one", () => {
  const legacy = {
    kind: "diffCard" as const,
    id: "d-legacy",
    path: "src/legacy.ts",
    added: 3,
    removed: 2,
    lifecycle: "applied" as const,
  };

  test("legacy card: honest unavailable state, no live diff substituted", () => {
    const livePending: PendingDiff = {
      path: "src/legacy.ts",
      oldContent: "old",
      newContent: "new",
      added: 50,
      removed: 1,
      registeredAt: "2026-09-25T02:00:00Z",
      turnId: "turn-z",
    };
    const markup = render(
      createElement(DiffTimelineCard, { item: legacy, defaultOpen: true }),
      { pendingDiffs: [livePending] },
    );
    expect(markup).toContain('data-diff-card-state="unavailable"');
    expect(markup).toContain('data-diff-card-evidence-unavailable="true"');
    expect(markup).toContain("Historical diff unavailable");
    // The current same-path diff is not this card's history, so it is not
    // shown, and its counts do not overwrite the card's own.
    expect(markup).not.toContain("+50");
    expect(markup).toContain("+3");
  });
});

describe("the final turn summary only counts net file changes", () => {
  test("a scratch file that ended at 0/0 is omitted from the Edited file count", () => {
    const markup = render(
      createElement(TurnDiffCards, {
        timeline: {
          schemaVersion: 1,
          host: { messageId: "answer-net", source: "chat", requestId: "req-net" },
          items: [
            { kind: "diffCard", id: "real", path: "tetris.html", added: 541, removed: 0, lifecycle: "applied", evidenceId: "ev-real", coverage: "tracked" },
            { kind: "diffCard", id: "scratch", path: "_tmp_check.js", added: 0, removed: 0, lifecycle: "applied", coverage: "untracked_mutation" },
          ],
        } as unknown as ToolTimeline,
      }),
    );

    expect(markup).toContain("Edited 1 file");
    expect(markup).toContain("tetris.html");
    expect(markup).not.toContain("_tmp_check.js");
    expect(markup).not.toContain("no change");
  });
});

describe("the turn Undo control follows the evidence", () => {
  // The Undo button is gated on a live session, and `renderToStaticMarkup`
  // reads a zustand store's *initial* state — so the click-through Undo and
  // its result states live in `turnEvidenceUndo.test.tsx`, which renders on
  // the client. A blocked Undo reason must not be dumped into the card before
  // the user has tried to Undo anything.
  test("unsupported coverage is silent by default", () => {
    const markup = render(
      createElement(TurnDiffCards, {
        timeline: {
          schemaVersion: 1,
          host: { messageId: "answer-ev", source: "chat", requestId: "req-ev" },
          items: [
            { kind: "diffCard", id: "d1", path: "src/c.ts", added: 4, removed: 1, lifecycle: "applied", evidenceId: "ev-1", coverage: "untracked_mutation" },
            { kind: "diffCard", id: "d2", path: "src/d.ts", added: 2, removed: 1, lifecycle: "applied", evidenceId: "ev-1", coverage: "unsupported" },
          ],
        } as unknown as ToolTimeline,
      }),
    );
    expect(markup).not.toContain('data-turn-diff-undo-blocked="true"');
    expect(markup).not.toContain("cannot safely undo only this turn");
    expect(markup).not.toContain("Undo unavailable");
  });
});

describe("the historical preview call is gone from the transcript card", () => {
  const cardSource = readFileSync(new URL("./DiffTimelineCard.tsx", import.meta.url), "utf8");
  const timelineSource = readFileSync(new URL("./ToolTimelineBlock.tsx", import.meta.url), "utf8");

  test("the card reads the evidence page, not the live applied-diff preview", () => {
    expect(cardSource).toContain("codeModeTurnEditDiffPage(");
    expect(cardSource).not.toContain("codeModeAppliedDiffPreview");
    // The old borrow-the-present lookup, in both its forms.
    expect(cardSource).not.toContain("appliedDiffs");
  });

  test("the turn header undo is evidence-bound, not a loop of path undos", () => {
    expect(timelineSource).toContain("codeModeUndoAssistantTurn(");
    expect(timelineSource).toContain("executeTurnUndo(");
    // `undoAppliedDiff` remains a fail-closed legacy projection for the Live
    // Diff panel; it is no longer reachable from the transcript.
    expect(timelineSource).not.toContain("undoAppliedDiff");
  });
});
