import { describe, expect, test } from "vitest";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { AgentRunEvidenceCard } from "./AgentRunEvidenceCard";
import { ToolTimelineBlock } from "./ToolTimelineBlock";
import type { ToolTimeline } from "../../lib/toolTimeline";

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
    expect(markup).toContain("src/main.rs");
    expect(markup).toContain("src/big.rs");
    expect(markup).toContain("+3");
    expect(markup).toContain("-1");
    expect(markup).toContain("round 1");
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
    expect(markup).toContain("data-agent-evidence-overflow");
    expect(markup).toContain("3 more files");
    // Every file is still present as a row reference? No — overflow rows are
    // summarized; the full evidence stays on the artifact/expandable surface.
    expect(markup).not.toContain("src/file-6.rs");
  });

  test("exact diffs render inline when a file row is expanded", () => {
    // Collapsed by default: no diff rows.
    const collapsed = renderToStaticMarkup(
      createElement(AgentRunEvidenceCard, { artifact: ARTIFACT }),
    );
    expect(collapsed).not.toContain("data-agent-evidence-diff");
    expect(collapsed).toContain("show diff");

    // Expanded: the EXACT recorded diff renders, verbatim.
    const expanded = renderToStaticMarkup(
      createElement(AgentRunEvidenceCard, {
        artifact: ARTIFACT,
        initiallyExpandedPaths: ["src/main.rs"],
      }),
    );
    expect(expanded).toContain("data-agent-evidence-diff");
    expect(expanded).toContain("let x = 1;");
    expect(expanded).toContain("@@ -1 +1,3 @@");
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
});
