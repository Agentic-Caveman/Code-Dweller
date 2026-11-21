import { describe, expect, test } from "vitest";
import { createElement } from "react";
import TestRenderer, { act } from "react-test-renderer";
import { renderToStaticMarkup } from "react-dom/server";
import { AgentRunEvidenceCard } from "./AgentRunEvidenceCard";
import { ToolTimelineBlock, TurnDiffCards } from "./ToolTimelineBlock";
import { ChatTimelineBubble } from "./ChatTimelineBubble";
import type { ToolTimeline } from "../../lib/toolTimeline";
import { ChatHistoryStoreProvider } from "../../stores/chatHistoryContext";
import { CodeModeStoreProvider } from "../../stores/codeModeContext";
import { createChatHistoryStore } from "../../stores/chatHistoryStore";
import { codeModeStoreForSessionId } from "../../stores/codeModeStore";

async function renderExpandedActivity(element: Parameters<typeof TestRenderer.create>[0]) {
  let renderer!: TestRenderer.ReactTestRenderer;
  await act(async () => { renderer = TestRenderer.create(element); });
  try {
    const header = renderer.root.findByProps({ "data-tool-timeline-task-work": "true" });
    expect(header.props["aria-expanded"]).toBe(false);
    await act(async () => { header.props.onClick(); });
    return JSON.stringify(renderer.toJSON());
  } finally {
    await act(async () => { renderer.unmount(); });
  }
}

const ARTIFACT = {
  kind: "agentRunEvidence" as const,
  runSessionId: "sess-run-2",
  runDisplayName: "CODING 2",
  correctionRound: 1,
  totalFiles: 5,
  files: [
    {
      path: "src/main.rs",
      op: "modified",
      added: 3,
      removed: 1,
      diff: "@@ -1 +1,3 @@\n fn main() {}\n+let x = 1;\n",
      truncated: false,
      toolCallId: "t-1",
      recordedAt: "2026-08-28T00:00:00Z",
    },
    {
      path: "src/big.rs",
      op: "created",
      added: 900,
      removed: 0,
      diff: "+huge body",
      truncated: false,
      toolCallId: "t-2",
      recordedAt: "2026-08-28T00:00:01Z",
    },
  ],
};

describe("AgentRunEvidenceCard (E1)", () => {
  test("renders per-file rows with +/- counts attributed to the run", () => {
    const markup = renderToStaticMarkup(createElement(AgentRunEvidenceCard, { artifact: ARTIFACT }));
    expect(markup).toContain("CODING 2");
    expect(markup).toContain("data-agent-run-evidence-session=\"sess-run-2\"");
    // A row reads as directory then filename, so the path is two spans.
    expect(markup).toContain('data-agent-evidence-display-path="src/main.rs"');
    expect(markup).toContain('data-agent-evidence-display-path="src/big.rs"');
    expect(markup).toContain("main.rs");
    expect(markup).toContain("big.rs");
    expect(markup).toContain("+3");
    expect(markup).toContain("-1");
    expect(markup).toContain("round 1");
    // The headline is what changed, not that evidence exists.
    expect(markup).toContain("Edited 5 files");
    expect(markup).toContain("+903");
  });

  test("bounded visual overflow: files beyond the visible window collapse with a count", () => {
    const many = {
      ...ARTIFACT,
      files: Array.from({ length: 7 }, (_, index) => ({
        path: `src/file-${index}.rs`,
        op: "modified",
        added: 1,
        removed: 0,
        diff: null,
        truncated: false,
        toolCallId: `t-${index}`,
        recordedAt: null,
      })),
    };
    const markup = renderToStaticMarkup(createElement(AgentRunEvidenceCard, { artifact: many }));
    // The list folds to a few rows and says how many it is holding back, so
    // the card stays a summary until the reader asks for the rest.
    expect(markup).toContain("data-agent-evidence-overflow");
    expect(markup).toContain("Show 4 more files");
    expect(markup).not.toContain('data-agent-evidence-display-path="src/file-6.rs"');
    expect(markup).toContain('data-agent-evidence-display-path="src/file-0.rs"');
  });

  test("exact diffs render inline when a file row is expanded", () => {
    // Collapsed by default: no diff rows.
    const collapsed = renderToStaticMarkup(
      createElement(AgentRunEvidenceCard, { artifact: ARTIFACT }),
    );
    expect(collapsed).not.toContain("data-agent-evidence-diff");
    expect(collapsed).toContain('data-agent-evidence-expanded="false"');

    // Expanded: the EXACT recorded diff renders, verbatim.
    const expanded = renderToStaticMarkup(
      createElement(AgentRunEvidenceCard, {
        artifact: ARTIFACT,
        initiallyExpandedPaths: ["src/main.rs"],
      }),
    );
    expect(expanded).toContain("data-agent-evidence-diff");
    expect(expanded).toContain("let x = 1;");
    // The exact recorded lines render through the shared diff body, so the
    // `@@` header is structure (a hunk with real line numbers) rather than a
    // line of the file printed as code.
    expect(expanded).toContain('data-git-diff-line-type="addition"');
    expect(expanded).toContain('data-git-diff-line-type="context"');
    expect(expanded).not.toContain("@@ -1 +1,3 @@");
  });
});

describe("ToolTimelineBlock replays file-edit evidence (E2)", () => {
  const timeline: ToolTimeline = {
    schemaVersion: 1,
    host: { messageId: "answer-1", source: "chat", requestId: "req-a1" },
    items: [
      {
        kind: "toolGroup",
        id: "run-tools:req-a1",
        title: "Tool work",
        tools: [
          {
            toolCallId: "t-small",
            toolName: "edit_file",
            status: "success",
            target: { summary: "Edit src/main.rs", path: "src/main.rs" },
            correlation: { toolCallId: "t-small", requestId: "req-a1", hostMessageId: "answer-1" },
            semantics: {
              kind: "fileEdit",
              path: "src/main.rs",
              op: "modified",
              added: 3,
              removed: 1,
              diff: "@@ -1 +1,3 @@\n fn main() {}\n+let x = 1;\n",
              truncated: false,
            },
          },
          {
            toolCallId: "t-live",
            toolName: "run_command",
            status: "running",
            target: { summary: "Run checks" },
            correlation: { toolCallId: "t-live", requestId: "req-a1", hostMessageId: "answer-1" },
          },
        ],
      },
    ],
  } as unknown as ToolTimeline;

  test("a restored run turn's file-edit row renders with exact edit evidence", () => {
    const markup = renderToStaticMarkup(
      createElement(ToolTimelineBlock, { timeline, streaming: true, answerStarted: false }),
    );
    expect(markup).toContain('data-tool-timeline-row="true"');
    expect(markup).toContain('data-tool-call-id="t-small"');
    expect(markup).toContain('data-tool-edit-added="true"');
    expect(markup).toContain("+3");
    expect(markup).toContain("-1");
    expect(markup).toContain("Edit src/main.rs");
  });

  test("renders a lost tool outcome as unknown rather than failed", async () => {
    const lostTimeline = {
      schemaVersion: 1,
      host: { messageId: "answer-lost", source: "chat", requestId: "req-lost" },
      items: [{
        kind: "toolGroup",
        id: "run-tools:req-lost",
        title: "Tool work",
        tools: [{
          toolCallId: "tool-lost",
          toolName: "run_command",
          status: "lost",
          target: { summary: "Run build" },
          correlation: { toolCallId: "tool-lost", requestId: "req-lost", hostMessageId: "answer-lost" },
        }],
      }],
    } as unknown as ToolTimeline;
    let renderer!: TestRenderer.ReactTestRenderer;
    await act(async () => {
      renderer = TestRenderer.create(
        createElement(ToolTimelineBlock, { timeline: lostTimeline, streaming: true, answerStarted: false }),
      );
    });
    const group = renderer.root.findByProps({ "data-tool-timeline-group": "true" });
    expect(group.props.className).toContain("w-full");
    act(() => group.findByType("button").props.onClick());

    const label = renderer.root.findByProps({ "data-tool-status-label": "lost" });
    expect(label.props.className).toContain("var(--status-amber)");
    expect(label.children.filter((child): child is string => typeof child === "string").join("")).toBe("outcome unknown");
    expect(label.children).not.toContain("execution failed");
    await act(async () => renderer.unmount());
  });
});

describe("one durable evidence artifact, three presentations", () => {
  test("summary is the human outcome: no worker name, round, paths or diffs", () => {
    const markup = renderToStaticMarkup(createElement(AgentRunEvidenceCard, { artifact: ARTIFACT, variant: "summary", disposition: "applied" }));
    expect(markup).toContain('data-agent-run-evidence-variant="summary"');
    expect(markup).toContain("Changed 5 files");
    expect(markup).toContain("Delegated work completed");
    expect(markup).not.toContain("CODING 2");
    expect(markup).not.toContain("round 1");
    expect(markup).not.toContain("main.rs");
    expect(markup).not.toContain("data-agent-evidence-diff");
  });

  test("pending integration never renders as applied, in any variant", () => {
    for (const variant of ["summary", "compact", "full"] as const) {
      const markup = renderToStaticMarkup(createElement(AgentRunEvidenceCard, { artifact: ARTIFACT, variant, disposition: "pending_review" }));
      expect(markup).toContain("ready to review");
      expect(markup).not.toContain("Changed 5 files");
      expect(markup).not.toContain("Delegated work completed");
      expect(markup).not.toContain(">applied<");
    }
  });

  test("a conflict stays a conflict in every variant", () => {
    for (const variant of ["summary", "compact", "full"] as const) {
      const markup = renderToStaticMarkup(createElement(AgentRunEvidenceCard, { artifact: ARTIFACT, variant, disposition: "conflict" }));
      expect(markup).toMatch(/conflict/i);
      expect(markup).not.toContain("Delegated work completed");
    }
  });

  test("unknown disposition claims nothing about landing", () => {
    const markup = renderToStaticMarkup(createElement(AgentRunEvidenceCard, { artifact: ARTIFACT, variant: "summary" }));
    expect(markup).toContain("5 files changed");
    expect(markup).toContain("by delegated work");
    expect(markup).not.toContain("completed");
  });

  test("compact names the worker and its change metrics", () => {
    const markup = renderToStaticMarkup(createElement(AgentRunEvidenceCard, { artifact: ARTIFACT, variant: "compact" }));
    expect(markup).toContain('data-agent-run-evidence-variant="compact"');
    expect(markup).toContain("CODING 2");
    expect(markup).toContain("5 files changed");
    expect(markup).toContain("+903");
    expect(markup).not.toContain("main.rs");
  });

  test("full keeps every file row", () => {
    const markup = renderToStaticMarkup(createElement(AgentRunEvidenceCard, { artifact: ARTIFACT, variant: "full" }));
    expect(markup).toContain('data-agent-evidence-display-path="src/main.rs"');
    expect(markup).not.toContain("data-agent-run-evidence-variant");
  });

  test("switching the presentation never touches the evidence object", () => {
    const frozen = JSON.stringify(ARTIFACT);
    for (const variant of ["summary", "compact", "full", "summary"] as const) {
      renderToStaticMarkup(createElement(AgentRunEvidenceCard, { artifact: ARTIFACT, variant }));
    }
    expect(JSON.stringify(ARTIFACT)).toBe(frozen);
  });

  test("the chat bubble picks the variant from the session's mode", () => {
    const parts = [{ kind: "evidence" as const, id: "e1", artifact: ARTIFACT }];
    const caveman = renderToStaticMarkup(createElement(ChatTimelineBubble, { parts, streaming: false, interactionMode: "caveman" }));
    const agentic = renderToStaticMarkup(createElement(ChatTimelineBubble, { parts, streaming: false, interactionMode: "agentic" }));
    const code = renderToStaticMarkup(createElement(ChatTimelineBubble, { parts, streaming: false, interactionMode: "code" }));
    expect(caveman).toContain('data-agent-run-evidence-variant="summary"');
    expect(agentic).toContain('data-agent-run-evidence-variant="compact"');
    expect(code).toContain('data-agent-evidence-display-path="src/main.rs"');
  });
});

describe("the tool timeline is projected by mode, not rebuilt", () => {
  const delegation = {
    schemaVersion: 1,
    host: { hostMessageId: "answer-2" },
    items: [
      {
        kind: "toolGroup",
        id: "group-d",
        title: "Used 2 tools",
        tools: [
          {
            toolCallId: "t-delegate",
            toolName: "delegate_agent",
            status: "success",
            target: { summary: "Used delegate_agent (objective=Build the report, profile=artifact, soul=WRITER)" },
            correlation: { toolCallId: "t-delegate", requestId: "req-d", hostMessageId: "answer-2" },
          },
          {
            toolCallId: "t-accept",
            toolName: "accept_agent",
            status: "running",
            target: { summary: "Used accept_agent (run_id=sess-writer-1)" },
            correlation: { toolCallId: "t-accept", requestId: "req-d", hostMessageId: "answer-2" },
          },
        ],
      },
    ],
  } as unknown as ToolTimeline;

  test("Caveman sees delegated work, never the protocol", async () => {
    const markup = await renderExpandedActivity(
      createElement(ToolTimelineBlock, { timeline: delegation, streaming: true, context: { detail: "human" } }),
    );
    expect(markup).not.toContain("Work · 2 steps");
    expect(markup).toContain("Worked with delegated tasks");
    expect(markup).toContain("Delegated work — Build the report");
    expect(markup).toContain("Accepted result");
    expect(markup).not.toContain("Used delegate_agent");
    expect(markup).not.toContain("sess-writer-1");
  });

  test("Agentic names the worker; Code keeps the canonical summary", async () => {
    const agentic = await renderExpandedActivity(
      createElement(ToolTimelineBlock, {
        timeline: delegation,
        streaming: true,
        context: { detail: "operational", runName: (id: string) => (id === "sess-writer-1" ? "WRITER 1" : null) },
      }),
    );
    expect(agentic).toContain("Started WRITER worker — Build the report");
    expect(agentic).toContain("WRITER 1 · accepted into Main workspace");
    const code = renderToStaticMarkup(createElement(ToolTimelineBlock, { timeline: delegation, streaming: true }));
    expect(code).toContain("Task work · 2 tool calls");
    expect(code).toContain("Used accept_agent (run_id=sess-writer-1)");
  });

  test("turn diffs: every mode uses the same inspectable change card", () => {
    const diffs = {
      schemaVersion: 1,
      host: { hostMessageId: "answer-3" },
      items: [
        { kind: "diffCard", id: "d1", path: "src/a.ts", added: 4, removed: 1, lifecycle: "applied" },
        { kind: "diffCard", id: "d2", path: "src/b.ts", added: 14, removed: 3, lifecycle: "applied" },
      ],
    } as unknown as ToolTimeline;
    const chat = createChatHistoryStore();
    const code = codeModeStoreForSessionId("turn-diff-card-test");
    const render = (detail: "summary" | "compact") => renderToStaticMarkup(
      createElement(
        ChatHistoryStoreProvider,
        { store: chat },
        createElement(
          CodeModeStoreProvider,
          { store: code },
          createElement(TurnDiffCards, { timeline: diffs, detail }),
        ),
      ),
    );
    const summary = render("summary");
    expect(summary).toContain("Edited 2 files");
    expect(summary).toContain("+18");
    expect(summary).toContain("src/a.ts");
    const compact = render("compact");
    expect(compact).toContain("Edited 2 files");
    expect(compact).toContain("+18");
    expect(compact).toContain("src/a.ts");
  });
});

describe("failed and blocked actions stay visible in every mode", () => {
  test("an output inspection has a neutral completion badge rather than job success", () => {
    const timeline = {
      schemaVersion: 1, host: { hostMessageId: "answer-read" },
      items: [{ kind: "toolGroup", id: "output-read", title: "Used a tool", tools: [{
        toolCallId: "read-job", toolName: "read_command_job", status: "success",
        target: { summary: "Inspect running command output" }, correlation: { toolCallId: "read-job" },
      }, {
        toolCallId: "active-job", toolName: "run_command", status: "running",
        target: { summary: "Running background task" }, correlation: { toolCallId: "active-job" },
      }] }],
    } as unknown as ToolTimeline;
    const markup = renderToStaticMarkup(createElement(ToolTimelineBlock, {
      timeline, streaming: true, context: { detail: "technical" },
    }));
    expect(markup).toContain("output read");
    expect(markup).not.toContain("text-[var(--status-green)]");
  });
  const failing = {
    schemaVersion: 1,
    host: { hostMessageId: "answer-4" },
    items: [
      {
        kind: "toolGroup",
        id: "group-f",
        title: "Used 2 tools",
        tools: [
          {
            toolCallId: "t-fail",
            toolName: "delegate_agent",
            status: "failed",
            target: { summary: "Used delegate_agent (objective=Ship it, profile=edit, soul=CODING)" },
            error: "capacity exhausted",
            correlation: { toolCallId: "t-fail", requestId: "req-f", hostMessageId: "answer-4" },
          },
          {
            toolCallId: "t-block",
            toolName: "run_command",
            status: "blocked",
            target: { summary: "Ran rm -rf build", commandPreview: "rm -rf build" },
            correlation: { toolCallId: "t-block", requestId: "req-f", hostMessageId: "answer-4" },
          },
          {
            // Live, so the group is open as it is mid-turn.
            toolCallId: "t-live",
            toolName: "wait_agent",
            status: "running",
            target: { summary: "Used wait_agent" },
            correlation: { toolCallId: "t-live", requestId: "req-f", hostMessageId: "answer-4" },
          },
        ],
      },
    ],
  } as unknown as ToolTimeline;

  test.each(["human", "operational", "technical"] as const)("%s", async (detail) => {
    const view = createElement(ToolTimelineBlock, { timeline: failing, streaming: true, context: { detail } });
    const markup = detail === "technical" ? renderToStaticMarkup(view) : await renderExpandedActivity(view);
    expect(markup).toContain(detail === "technical" ? 'data-tool-status="failed"' : '"data-tool-status":"failed"');
    expect(markup).toContain(detail === "technical" ? 'data-tool-status="blocked"' : '"data-tool-status":"blocked"');
    expect(markup).toContain("execution failed");
    expect(markup).toContain("blocked");
  });
});
