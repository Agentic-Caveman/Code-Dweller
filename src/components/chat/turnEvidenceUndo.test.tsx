import { beforeEach, describe, expect, test, vi } from "vitest";
import { createElement, Fragment, type ReactNode } from "react";
import { LiveDiffPanel } from "../LiveDiffPanel";
import { AgentRunEvidenceCard } from "./AgentRunEvidenceCard";
import { sessionWorkspaceHasSurface } from "../../stores/workspaceLayoutStore";
import TestRenderer from "react-test-renderer";
import { chatHistoryStoreForSessionId } from "../../stores/chatHistoryStore";
import { ChatHistoryStoreProvider } from "../../stores/chatHistoryContext";
import { CodeModeStoreProvider } from "../../stores/codeModeContext";
import { codeModeStoreForSessionId, type CodeModeStoreHook } from "../../stores/codeModeStore";
import type { ToolTimeline } from "../../lib/toolTimeline";
import type { AppliedDiff, PendingDiff, TurnEditDiffPage, TurnUndoResult } from "../../ipc/codeMode";
import { DiffTimelineCard } from "./DiffTimelineCard";
import { TurnDiffCards } from "./ToolTimelineBlock";

/**
 * The turn-evidence behaviour that only exists once a surface is live: the
 * lazy evidence fetch, paging, and the Undo button actually issuing commands.
 *
 * `renderToStaticMarkup` cannot cover any of it — it never runs effects or
 * handlers, and a zustand hook read during it returns the store's *initial*
 * state, so a session-gated control would not even render. This file renders
 * on the client instead, with the two evidence IPC calls stubbed so the exact
 * commands the UI issues are observable.
 */

(globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;

const ipc = vi.hoisted(() => ({
  undoAssistantTurn: vi.fn(),
  turnEditDiffPage: vi.fn(),
  appliedPreview: vi.fn(),
  releaseWatch: vi.fn().mockResolvedValue(undefined),
}));

vi.mock("../../ipc/codeMode", async (importOriginal) => {
  const actual = await importOriginal<typeof import("../../ipc/codeMode")>();
  return {
    ...actual,
    codeModeUndoAssistantTurn: ipc.undoAssistantTurn,
    codeModeTurnEditDiffPage: ipc.turnEditDiffPage,
    codeModeAppliedDiffPreview: ipc.appliedPreview,
    codeModeReleaseWorkspaceWatch: ipc.releaseWatch,
  };
});

let sequence = 0;

interface Mounted {
  tree: TestRenderer.ReactTestRenderer;
  sessionId: string;
  refresh: ReturnType<typeof vi.fn>;
  rejectDiff: ReturnType<typeof vi.fn>;
}

async function mount(
  ui: ReactNode,
  live: { pendingDiffs?: PendingDiff[]; appliedDiffs?: AppliedDiff[] } = {},
): Promise<Mounted> {
  sequence += 1;
  const sessionId = `turn-evidence-live-${sequence}`;
  const chat = chatHistoryStoreForSessionId(sessionId);
  chat.setState({ sessionId });
  const codeMode: CodeModeStoreHook = codeModeStoreForSessionId(sessionId);
  const refresh = vi.fn(async () => undefined);
  const rejectDiff = vi.fn(async () => undefined);
  // The workspace refresh and the per-path reject are store actions, so they
  // can be observed and counted without standing up the rest of the backend.
  codeMode.setState({
    sessionId,
    pendingDiffs: live.pendingDiffs ?? [],
    appliedDiffs: live.appliedDiffs ?? [],
    refresh: refresh as never,
    rejectDiff: rejectDiff as never,
  });
  let tree: TestRenderer.ReactTestRenderer | null = null;
  await TestRenderer.act(async () => {
    tree = TestRenderer.create(
      createElement(
        ChatHistoryStoreProvider,
        { store: chat },
        createElement(CodeModeStoreProvider, { store: codeMode }, ui),
      ),
    );
  });
  return { tree: tree as unknown as TestRenderer.ReactTestRenderer, sessionId, refresh, rejectDiff };
}

function allText(tree: TestRenderer.ReactTestRenderer): string {
  const out: string[] = [];
  const walk = (node: unknown) => {
    if (node === null || node === undefined || node === false) return;
    if (typeof node === "string" || typeof node === "number") {
      out.push(String(node));
      return;
    }
    if (Array.isArray(node)) {
      node.forEach(walk);
      return;
    }
    const element = node as { children?: unknown };
    if (element.children) walk(element.children);
  };
  walk(tree.toJSON());
  // Concatenated, not space-joined: the diff body highlights syntax, so one
  // rendered line arrives as several adjacent text nodes.
  return out.join("");
}

function nodesWith(tree: TestRenderer.ReactTestRenderer, flag: string, value: string = "true") {
  return tree.root.findAll(
    (node) => typeof node.type === "string" && (node.props as Record<string, unknown>)[flag] === value,
  );
}

/** The Undo result notice, whatever tone it came back with. */
function undoNotice(tree: TestRenderer.ReactTestRenderer) {
  return tree.root.find(
    (node) =>
      typeof node.type === "string" &&
      typeof (node.props as Record<string, unknown>)["data-turn-undo-tone"] === "string",
  );
}

/** Lets every already-resolved promise in the click's chain settle, then
 *  flushes the state updates they queued. */
async function flush() {
  await TestRenderer.act(async () => {
    await new Promise((resolve) => setTimeout(resolve, 0));
  });
}

async function click(tree: TestRenderer.ReactTestRenderer, flag: string) {
  const [node] = nodesWith(tree, flag);
  if (!node) throw new Error(`no element carries ${flag}`);
  await TestRenderer.act(async () => {
    (node.props as { onClick?: () => void }).onClick?.();
  });
  await flush();
}

/** The card's own header toggle — the only control the card renders. */
async function expandCard(tree: TestRenderer.ReactTestRenderer) {
  const toggle = tree.root.findAll(
    (node) => node.type === "button" && typeof (node.props as { title?: string }).title === "string",
  )[0];
  if (!toggle) throw new Error("the diff card rendered no toggle");
  await TestRenderer.act(async () => {
    (toggle.props as { onClick: () => void }).onClick();
  });
  await flush();
}

function timelineWith(cards: unknown[]): ToolTimeline {
  return {
    schemaVersion: 1,
    host: { messageId: "answer-ev", source: "chat", requestId: "req-ev" },
    items: cards,
  } as unknown as ToolTimeline;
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

beforeEach(() => {
  ipc.undoAssistantTurn.mockReset();
  ipc.turnEditDiffPage.mockReset();
  ipc.appliedPreview.mockReset();
});

describe("the historical body is fetched on expand, and only from the evidence", () => {
  const item = {
    kind: "diffCard" as const,
    id: "d1",
    path: "src/a.ts",
    added: 1,
    removed: 1,
    lifecycle: "applied" as const,
    evidenceId: "ev-1",
    coverage: "tracked" as const,
  };

  test("nothing is fetched until the card is opened", async () => {
    const { tree } = await mount(createElement(DiffTimelineCard, { item, turnId: "turn-a" }));
    expect(ipc.turnEditDiffPage).not.toHaveBeenCalled();
    expect(allText(tree)).not.toContain("Historical evidence unavailable");
  });

  test("expanding asks the backend for this turn's page and renders it", async () => {
    ipc.turnEditDiffPage.mockResolvedValue(
      page({ diff: "diff --git a/src/a.ts b/src/a.ts\n@@ -1 +1 @@\n-OLD_TURN_BODY\n+HISTORICAL_TURN_BODY\n" }),
    );
    const { tree, sessionId } = await mount(createElement(DiffTimelineCard, { item, turnId: "turn-a" }));
    await expandCard(tree);

    expect(ipc.turnEditDiffPage).toHaveBeenCalledTimes(1);
    expect(ipc.turnEditDiffPage).toHaveBeenCalledWith("ev-1", "src/a.ts", sessionId, expect.anything());
    const options = ipc.turnEditDiffPage.mock.calls[0][3];
    expect(options.cursor).toBeUndefined();
    expect(options.maxBytes).toBeGreaterThan(0);
    const text = allText(tree);
    expect(text).toContain("HISTORICAL_TURN_BODY");
    expect(text).toContain("OLD_TURN_BODY");
    expect(text).not.toContain("Loading historical evidence");
  });

  test("unsupported undo coverage still renders the recorded historical diff", async () => {
    ipc.turnEditDiffPage.mockResolvedValue(
      page({
        coverage: "unsupported",
        diff: "diff --git a/src/a.ts b/src/a.ts\n@@ -1 +1 @@\n-BEFORE_PATCH\n+AFTER_PATCH\n",
      }),
    );
    const unsupported = { ...item, coverage: "unsupported" as const };
    const { tree } = await mount(createElement(DiffTimelineCard, { item: unsupported, turnId: "turn-a" }));
    await expandCard(tree);

    const text = allText(tree);
    expect(text).toContain("BEFORE_PATCH");
    expect(text).toContain("AFTER_PATCH");
    expect(text).not.toContain("Undo unavailable");
    expect(text).not.toContain("cannot safely undo only this turn");
  });

  test("a current untracked mutation is not mislabeled as legacy missing evidence", async () => {
    const untracked = {
      ...item,
      evidenceId: undefined,
      coverage: "untracked_mutation" as const,
    };
    const { tree } = await mount(createElement(DiffTimelineCard, {
      item: untracked,
      turnId: "turn-a",
      defaultOpen: true,
    }));

    const text = allText(tree);
    expect(text).toContain("Historical diff unavailable");
    expect(text).not.toContain("Undo unavailable");
    expect(text).not.toContain("cannot safely undo only this turn");
    expect(text).not.toContain("recorded before per-turn edit evidence existed");
  });

  test("a second page is fetched with the cursor, and the two join into one body", async () => {
    // Real pages are byte slices of one unified diff, so each carries the same
    // kind of +/- prefixed lines the backend's `make_diff` produces.
    ipc.turnEditDiffPage
      .mockResolvedValueOnce(
        page({ diff: "@@ -1,1 +1,2 @@\n-REMOVED_BY_PAGE_ONE\n+ADDED_BY_PAGE_ONE\n", nextCursor: "40", complete: false, totalBytes: 80 }),
      )
      .mockResolvedValueOnce(
        page({ diff: "+ADDED_BY_PAGE_TWO\n", nextCursor: null, complete: true, totalBytes: 80 }),
      );
    const { tree, sessionId } = await mount(createElement(DiffTimelineCard, { item, turnId: "turn-a" }));
    await expandCard(tree);
    expect(allText(tree)).toContain("Load more of this diff");
    expect(allText(tree)).toContain("ADDED_BY_PAGE_ONE");
    expect(allText(tree)).not.toContain("ADDED_BY_PAGE_TWO");

    await click(tree, "data-diff-card-evidence-more");
    expect(ipc.turnEditDiffPage).toHaveBeenCalledTimes(2);
    expect(ipc.turnEditDiffPage.mock.calls[1][0]).toBe("ev-1");
    expect(ipc.turnEditDiffPage.mock.calls[1][2]).toBe(sessionId);
    expect(ipc.turnEditDiffPage.mock.calls[1][3].cursor).toBe("40");
    const text = allText(tree);
    expect(text).toContain("ADDED_BY_PAGE_ONE");
    expect(text).toContain("ADDED_BY_PAGE_TWO");
    expect(text).not.toContain("Load more of this diff");
  });

  test("an unreadable evidence record is reported, never replaced by a live diff", async () => {
    ipc.turnEditDiffPage.mockRejectedValue("turn edit evidence not found");
    const laterPending: PendingDiff = {
      path: "src/a.ts",
      oldContent: "OLD_TURN_BODY",
      newContent: "LATER_TURN_WINS",
      added: 42,
      removed: 0,
      registeredAt: "2026-09-25T03:00:00Z",
      turnId: "turn-b",
    };
    const { tree } = await mount(createElement(DiffTimelineCard, { item, turnId: "turn-a" }), {
      pendingDiffs: [laterPending],
    });
    await expandCard(tree);
    const text = allText(tree);
    expect(text).toContain("Historical evidence unavailable");
    expect(text).toContain("turn edit evidence not found");
    expect(text).not.toContain("LATER_TURN_WINS");
  });
});

describe("Undo is one command per tracked turn, then one refresh", () => {
  test("a three-file turn is a single exact-turn Undo, not three path undos", async () => {
    ipc.undoAssistantTurn.mockResolvedValue({
      evidenceId: "ev-1",
      status: "undone",
      restoredPaths: ["src/a.ts", "src/b.ts", "src/c.ts"],
    } as TurnUndoResult);
    const { tree, sessionId, refresh, rejectDiff } = await mount(
      createElement(TurnDiffCards, {
        timeline: timelineWith([
          { kind: "diffCard", id: "d1", path: "src/a.ts", added: 4, removed: 1, lifecycle: "applied", evidenceId: "ev-1", coverage: "tracked" },
          { kind: "diffCard", id: "d2", path: "src/b.ts", added: 2, removed: 1, lifecycle: "applied", evidenceId: "ev-1", coverage: "tracked" },
          { kind: "diffCard", id: "d3", path: "src/c.ts", added: 1, removed: 0, lifecycle: "applied", evidenceId: "ev-1", coverage: "tracked" },
        ]),
      }),
    );
    await click(tree, "data-turn-diff-undo");
    expect(ipc.undoAssistantTurn).toHaveBeenCalledTimes(1);
    expect(ipc.undoAssistantTurn).toHaveBeenCalledWith("ev-1", sessionId);
    expect(rejectDiff).not.toHaveBeenCalled();
    // Exactly one refresh at the end, so Live Diff is not left stale.
    expect(refresh).toHaveBeenCalledTimes(1);
    expect(nodesWith(tree, "data-turn-undo-tone", "success")).toHaveLength(1);
    expect(nodesWith(tree, "data-turn-undo-status", "undone")).toHaveLength(1);
    expect(allText(tree)).toContain("Turn changes undone");
  });

  test("unsupported coverage stays quiet until Undo is attempted, then says why", async () => {
    const { tree } = await mount(
      createElement(TurnDiffCards, {
        timeline: timelineWith([
          { kind: "diffCard", id: "d1", path: "src/c.ts", added: 4, removed: 1, lifecycle: "applied", evidenceId: "ev-1", coverage: "untracked_mutation" },
        ]),
      }),
    );
    expect(nodesWith(tree, "data-turn-diff-undo")).toHaveLength(1);
    expect(ipc.undoAssistantTurn).not.toHaveBeenCalled();
    // Review stays: refusing to Undo is not hiding the changes.
    expect(nodesWith(tree, "data-turn-diff-review")).toHaveLength(1);
    expect(nodesWith(tree, "data-turn-diff-undo-blocked")).toHaveLength(0);
    expect(allText(tree)).not.toContain("cannot safely undo only this turn");

    await click(tree, "data-turn-diff-undo");
    expect(allText(tree)).toContain("cannot safely undo only this turn");
    expect(nodesWith(tree, "data-turn-diff-undo-blocked")).toHaveLength(1);
    expect(ipc.undoAssistantTurn).not.toHaveBeenCalled();
  });

  test("a mixed tracked and untracked turn does not partially undo behind the user's back", async () => {
    const { tree, refresh } = await mount(
      createElement(TurnDiffCards, {
        timeline: timelineWith([
          { kind: "diffCard", id: "d1", path: "src/tracked.ts", added: 4, removed: 1, lifecycle: "applied", evidenceId: "ev-1", coverage: "tracked" },
          { kind: "diffCard", id: "d2", path: "src/untracked.ts", added: 1, removed: 0, lifecycle: "applied", coverage: "untracked_mutation" },
        ]),
      }),
    );

    expect(allText(tree)).not.toContain("Undo unavailable");
    await click(tree, "data-turn-diff-undo");
    expect(ipc.undoAssistantTurn).not.toHaveBeenCalled();
    expect(refresh).not.toHaveBeenCalled();
    expect(allText(tree)).toContain("src/untracked.ts");
    expect(allText(tree)).toContain("Undo unavailable");
  });

  test("pending-only staging still uses the real per-path reject", async () => {
    const staged: PendingDiff = {
      path: "src/staged.ts",
      oldContent: "a",
      newContent: "b",
      added: 1,
      removed: 1,
      registeredAt: "2026-09-25T04:00:00Z",
    };
    const { tree, refresh, rejectDiff } = await mount(
      createElement(TurnDiffCards, {
        timeline: timelineWith([
          { kind: "diffCard", id: "d1", path: "src/staged.ts", added: 1, removed: 1, lifecycle: "pending" },
        ]),
      }),
      { pendingDiffs: [staged] },
    );
    await click(tree, "data-turn-diff-undo");
    expect(ipc.undoAssistantTurn).not.toHaveBeenCalled();
    expect(rejectDiff).toHaveBeenCalledWith("src/staged.ts");
    expect(refresh).toHaveBeenCalledTimes(1);
  });
});

describe("Undo results are never dressed up as success", () => {
  async function undoOnce(result: TurnUndoResult) {
    ipc.undoAssistantTurn.mockResolvedValue(result);
    const { tree } = await mount(
      createElement(TurnDiffCards, {
        timeline: timelineWith([
          { kind: "diffCard", id: "d1", path: "src/a.ts", added: 4, removed: 1, lifecycle: "applied", evidenceId: "ev-1", coverage: "tracked" },
        ]),
      }),
    );
    await click(tree, "data-turn-diff-undo");
    let tone: string | undefined;
    try {
      tone = undoNotice(tree).props["data-turn-undo-tone"] as string;
    } catch {
      tone = undefined;
    }
    return { tree, tone, text: allText(tree) };
  }

  test("a conflict is a conflict, and it names the files", async () => {
    const { tone, text } = await undoOnce({
      evidenceId: "ev-1",
      status: "conflict",
      unrestoredPaths: ["src/a.ts"],
      conflicts: [
        { path: "src/a.ts", expectedSha256: "aa", actualSha256: "bb", expectedExisted: true, actualExisted: true, reason: "diverged" },
      ],
    });
    expect(tone).toBe("conflict");
    expect(text).toContain("changed after this turn");
    expect(text).toContain("src/a.ts");
    expect(text).not.toContain("Turn changes undone");
  });

  test("a partial undo reports both halves and the recovery id", async () => {
    const { tone, text } = await undoOnce({
      evidenceId: "ev-1",
      status: "partialUndo",
      restoredPaths: ["src/a.ts"],
      unrestoredPaths: ["src/b.ts"],
      recoveryId: "rec-77",
    });
    expect(tone).toBe("partial");
    expect(text).toContain("Restored: src/a.ts");
    expect(text).toContain("Not restored: src/b.ts");
    expect(text).toContain("Recovery id: rec-77");
    expect(text).not.toContain("Turn changes undone");
  });

  test("a plain undo is reported as undone", async () => {
    const { tone, text } = await undoOnce({
      evidenceId: "ev-1",
      status: "undone",
      restoredPaths: ["src/a.ts"],
    });
    expect(tone).toBe("success");
    expect(text).toContain("Turn changes undone");
  });
});

describe("Review navigates to the clicked turn's evidence, not the working tree", () => {
  const older = timelineWith([
    { kind: "diffCard", id: "older-file", path: "the_cave/calendar.html", added: 5, removed: 5, lifecycle: "applied", evidenceId: "ev-older", coverage: "tracked" },
  ]);
  older.host = { ...older.host, messageId: "older-turn", requestId: "older-request" };
  const latest = timelineWith([
    { kind: "diffCard", id: "newer-file", path: "the_cave/calendar.html", added: 1, removed: 2, lifecycle: "applied", evidenceId: "ev-latest", coverage: "tracked" },
  ]);
  latest.host = { ...latest.host, messageId: "latest-turn", requestId: "latest-request" };

  test("Review clears stale scope, opens the exact historical patch, and Last Turn uses the latest evidence", async () => {
    ipc.turnEditDiffPage.mockImplementation(async (id: string, path: string) => page({
      evidenceId: id, path,
      diff: id === "ev-older"
        ? "@@ -1,5 +1,5 @@\n-a\n-b\n-c\n-d\n-e\n+OLDER_TURN\n+g\n+h\n+i\n+j\n"
        : "@@ -38,2 +38,1 @@\n-first note\n-second note\n+LATEST_TURN\n",
    }));
    const { tree, sessionId } = await mount(createElement(Fragment, null,
      createElement(TurnDiffCards, { timeline: older }),
      createElement(TurnDiffCards, { timeline: latest }),
      createElement(LiveDiffPanel),
    ), { appliedDiffs: [{ path: "the_cave/calendar.html", turnId: "latest-turn", appliedAt: "latest", snapshotPath: "first-snapshot", existed: false, added: 163, removed: 0 }] });
    const code = codeModeStoreForSessionId(sessionId);
    const other = codeModeStoreForSessionId(sessionId + "-other");
    const chat = chatHistoryStoreForSessionId(sessionId);
    await TestRenderer.act(async () => {
      chat.setState({ messages: [
        { id: older.host.messageId, role: "assistant", content: "older", status: "ready", toolTimeline: older },
        { id: latest.host.messageId, role: "assistant", content: "latest", status: "ready", toolTimeline: latest },
      ] });
      code.setState({ diffScope: { kind: "file", path: "unrelated.ts" } });
    });
    await TestRenderer.act(async () => {
      nodesWith(tree, "data-turn-diff-review")[0].props.onClick();
    });
    await flush();
    expect(sessionWorkspaceHasSurface(sessionId, "diff")).toBe(true);
    expect(code.getState().diffView).toBe("review");
    expect(code.getState().diffScope).toBeNull();
    expect(other.getState().diffView).toBe("uncommitted");
    expect(ipc.turnEditDiffPage).toHaveBeenCalledWith("ev-older", "the_cave/calendar.html", sessionId, expect.anything());
    expect(allText(tree)).toContain("OLDER_TURN");
    expect(allText(tree)).not.toContain("LATEST_TURN");
    expect(allText(tree)).not.toContain("+163");
    expect(ipc.appliedPreview).not.toHaveBeenCalled();
    await TestRenderer.act(async () => {
      nodesWith(tree, "data-turn-diff-review")[1].props.onClick();
    });
    await flush();
    expect(allText(tree)).toContain("LATEST_TURN");
    expect(allText(tree)).not.toContain("OLDER_TURN");
    expect(ipc.turnEditDiffPage).toHaveBeenLastCalledWith("ev-latest", "the_cave/calendar.html", sessionId, expect.anything());
    await TestRenderer.act(async () => code.getState().setDiffView("last_turn"));
    await flush();
    expect(code.getState().reviewTarget).toBeNull();
    expect(allText(tree)).toContain("LATEST_TURN");
    expect(allText(tree)).not.toContain("+163");
    // The sidebar does not expose the session-wide path undo or Undo All.
    expect(nodesWith(tree, "data-live-diff-action", "undo")).toHaveLength(0);
    const panel = nodesWith(tree, "data-live-diff-evidence-view", "last_turn")[0];
    ipc.undoAssistantTurn.mockResolvedValue({ evidenceId: "ev-latest", status: "undone", restoredPaths: ["the_cave/calendar.html"] });
    await TestRenderer.act(async () => {
      panel.find(node => node.type === "button" && node.props["data-turn-diff-undo"] === "true").props.onClick();
    });
    await flush();
    expect(ipc.undoAssistantTurn).toHaveBeenCalledWith("ev-latest", sessionId);
    expect(ipc.undoAssistantTurn).toHaveBeenCalledTimes(1);
    await TestRenderer.act(async () => tree.unmount());
  });

  test("a run evidence Review also opens its own recorded patch", async () => {
    const artifact = { kind: "agentRunEvidence" as const, runSessionId: "worker-x", runDisplayName: "Worker", correctionRound: 1, files: [
      { path: "worker.txt", op: "edit", added: 1, removed: 1, toolCallId: "worker-call", diff: "@@ -1 +1 @@\n-old\n+RUN_ONLY_BODY\n" },
    ] };
    const { tree, sessionId } = await mount(createElement(Fragment, null,
      createElement(AgentRunEvidenceCard, { artifact }),
      createElement(LiveDiffPanel),
    ));
    await click(tree, "data-agent-evidence-review");
    expect(codeModeStoreForSessionId(sessionId).getState().reviewTarget?.kind).toBe("run");
    expect(allText(tree)).toContain("RUN_ONLY_BODY");
    expect(ipc.turnEditDiffPage).not.toHaveBeenCalled();
    expect(ipc.appliedPreview).not.toHaveBeenCalled();
    await TestRenderer.act(async () => tree.unmount());
  });
});
