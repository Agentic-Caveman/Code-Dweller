import { describe, expect, test } from "bun:test";
import { createElement, Fragment } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import {
  ToolTimelineBlock,
  resolveToolGroupOpen,
} from "../src/components/chat/ToolTimelineBlock";
import type { ChatTimelineMessage } from "../src/stores/chatHistoryStore";
import type { ToolCallStatus, ToolTimeline } from "../src/lib/toolTimeline";
import { readFileSync } from "node:fs";

function htmlText(markup: string): string {
  return markup.replace(/<[^>]*>/g, " ").replace(/\s+/g, " ").trim();
}

function timelineFor(status: ToolCallStatus): ToolTimeline {
  return {
    schemaVersion: 1,
    host: { messageId: "assistant-render-1", source: "chat", requestId: "render-req-1" },
    items: [
      { kind: "progress", id: "progress-1", content: "Let me inspect the workspace first." },
      {
        kind: "toolGroup",
        id: "group-1",
        title: "Ran 1 command",
        tools: [
          {
            toolCallId: "call-render-1",
            toolName: "run_command",
            status,
            target: {
              summary: "Ran workspace listing",
              cwd: "E:\\code_dweller_tauri_dev",
              commandPreview: "Get-ChildItem src",
              path: "E:\\code_dweller_tauri_dev\\src",
              url: "https://example.test/docs",
              query: "tool timeline renderer",
            },
            correlation: {
              toolCallId: "call-render-1",
              requestId: "render-req-1",
              hostMessageId: "assistant-render-1",
            },
            runtime: "powershell",
            output: {
              stdout: "src\\App.tsx\nsrc\\lib\\toolTimeline.ts",
              stderr: "warning: trimmed",
              exitCode: 0,
              matchCount: 2,
              entryCount: 7,
              text: "rendered text preview",
            },
            error: status === "failed" ? "command failed" : undefined,
            permission: {
              actionClass: "action:read-file",
              userFacingTitle: "Inspect local files",
              userFacingRisk: "Reads project files only.",
              reason: "The tool needs to list source files.",
            },
          },
        ],
      },
      {
        kind: "checkpoint",
        id: "checkpoint-1",
        checkpoint: {
          checkpointId: "twc-1",
          collapsedPairs: 2,
          retainedPairs: 0,
          toolWorkspaceTokensBefore: 3200,
          toolWorkspaceTokensAfter: 1400,
          compactedPromptFootprint: 1800,
          serializationChannel: "user-envelope",
        },
      },
    ],
  };
}

describe("ToolTimelineBlock rendering", () => {
  test("redirect rows render recoverable native-tool guidance without denial copy", () => {
    const timeline = timelineFor("redirect" as ToolCallStatus);
    const tool = timeline.items.find((item) => item.kind === "toolGroup")!.tools[0];
    tool.output = {
      useTool: "list_directory",
      instruction: "Call list_directory instead of run_command.",
    };
    const text = htmlText(
      renderToStaticMarkup(createElement(ToolTimelineBlock, { timeline, streaming: true })),
    );
    expect(text).toContain("Redirected");
    expect(text).toContain("list_directory");
    expect(text).not.toContain("Denied");
    expect(text).not.toContain("Execution failed");
  });

  test("completion clears live expansion without disabling later manual expansion", () => {
    expect(resolveToolGroupOpen({ auto: false, override: true, streaming: false, wasStreaming: true })).toBe(false);
    expect(resolveToolGroupOpen({ auto: false, override: true, streaming: false, wasStreaming: false })).toBe(true);

    // Mid-stream final answer collapses groups even over a manual expand.
    expect(
      resolveToolGroupOpen({ auto: true, override: true, streaming: true, wasStreaming: true, answering: true }),
    ).toBe(false);
    // Without trailing answer content, a manual expand still wins while streaming.
    expect(
      resolveToolGroupOpen({ auto: false, override: true, streaming: true, wasStreaming: true, answering: false }),
    ).toBe(true);

    const source = readFileSync(new URL("../src/components/chat/ToolTimelineBlock.tsx", import.meta.url), "utf8");
    expect(source).toContain("groupOpenState.delete(item.id)");
    expect(source).toContain("wasStreamingRef.current = streaming");

    const appSource = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
    expect(appSource).toContain("} else if (wasStreamingRef.current) {");
    expect(appSource).toContain("setOpen(false)");
  });

  test("while streaming, the latest group shows its row after the progress line", () => {
    const message: ChatTimelineMessage = {
      id: "assistant-render-1",
      role: "assistant",
      content: "The workspace contains the chat UI and timeline assembler.",
      status: "streaming",
      createdAt: 1,
      toolTimeline: timelineFor("success"),
    };

    const markup = renderToStaticMarkup(
      createElement(
        Fragment,
        null,
        createElement(ToolTimelineBlock, { timeline: message.toolTimeline, streaming: true }),
        createElement("div", { "data-final-answer": "true" }, message.content),
      ),
    );

    expect(markup.indexOf('data-tool-timeline-progress="true"')).toBeLessThan(markup.indexOf('data-tool-call-id="call-render-1"'));
    expect(markup.match(/data-tool-call-id="call-render-1"/g)).toHaveLength(1);
    expect(markup).toContain('data-tool-status="success"');
    expect(markup).toContain('data-tool-timeline-checkpoint="true"');
    expect(markup).toContain("Checkpointed 2 completed tool pairs");
    expect(markup).toContain("via user-envelope");
    expect(markup).toContain("footprint 1800");
    // The active group is expanded, so its row summary is visible…
    expect(markup).toContain("Ran workspace listing");
    // …but the row itself spawns collapsed, so its detail block stays out of the markup.
    expect(markup).not.toContain("Get-ChildItem src");
    expect(markup).not.toContain("exitCode");

    const finalAnswerMarkup = markup.slice(markup.indexOf('data-final-answer="true"'));
    expect(htmlText(finalAnswerMarkup)).toContain(message.content);
    expect(htmlText(finalAnswerMarkup)).not.toContain("Let me inspect the workspace first.");
    expect(htmlText(finalAnswerMarkup)).not.toContain("Checkpointed 2 completed tool pairs");
  });

  test("a finished turn collapses its command group to the title", () => {
    // Not streaming -> the turn has ended, so the group tidies up to just its
    // summary line (image 2) and hides the row, even though it is the last item.
    const markup = renderToStaticMarkup(
      createElement(ToolTimelineBlock, { timeline: timelineFor("success"), streaming: false }),
    );

    expect(markup).toContain("Ran 1 command");
    expect(markup).toContain("Checkpointed 2 completed tool pairs");
    expect(markup).not.toContain('data-tool-call-id="call-render-1"');
    expect(markup).not.toContain("Ran workspace listing");
  });

  test("streaming success and denied rows render without duplicate rows", () => {
    const successMarkup = renderToStaticMarkup(createElement(ToolTimelineBlock, { timeline: timelineFor("success"), streaming: true }));
    const deniedMarkup = renderToStaticMarkup(createElement(ToolTimelineBlock, { timeline: timelineFor("denied"), streaming: true }));

    expect(successMarkup).toContain('data-tool-status="success"');
    expect(successMarkup.match(/data-tool-call-id="call-render-1"/g)).toHaveLength(1);
    expect(successMarkup).toContain("Ran workspace listing");
    // Audit detail lives behind the per-row toggle, so a collapsed row omits it.
    expect(successMarkup).not.toContain("Inspect local files");

    expect(deniedMarkup).toContain('data-tool-status="denied"');
    expect(deniedMarkup.match(/data-tool-call-id="call-render-1"/g)).toHaveLength(1);
  });

  test("status badges distinguish blocked, review, execution-failure, and waiting", () => {
    // Authorized command that failed to spawn (the `date` case) reads as
    // "execution failed", not a denial.
    const failedMarkup = renderToStaticMarkup(
      createElement(ToolTimelineBlock, { timeline: timelineFor("failed"), streaming: true }),
    );
    expect(failedMarkup).toContain('data-tool-status="failed"');
    expect(failedMarkup).toContain("execution failed");

    // Hard boundary / containment refusal reads as "blocked" (never prompted),
    // distinct from a user/policy "denied".
    const blockedMarkup = renderToStaticMarkup(
      createElement(ToolTimelineBlock, { timeline: timelineFor("blocked"), streaming: true }),
    );
    expect(blockedMarkup).toContain('data-tool-status="blocked"');
    expect(blockedMarkup).toContain("blocked");

    // Persistence broker hand-off reads as "under review".
    const reviewMarkup = renderToStaticMarkup(
      createElement(ToolTimelineBlock, { timeline: timelineFor("review"), streaming: true }),
    );
    expect(reviewMarkup).toContain('data-tool-status="review"');
    expect(reviewMarkup).toContain("under review");

    // A pending prompt reads as "waiting".
    const waitingMarkup = renderToStaticMarkup(
      createElement(ToolTimelineBlock, {
        timeline: timelineFor("permission_required"),
        streaming: true,
      }),
    );
    expect(waitingMarkup).toContain('data-tool-status="permission_required"');
    expect(waitingMarkup).toContain("waiting");
  });

  test("a superseded group collapses while the latest stays open (mid-stream)", () => {
    const timeline: ToolTimeline = {
      schemaVersion: 1,
      host: { messageId: "assistant-render-2", source: "chat", requestId: "render-req-2" },
      items: [
        {
          kind: "toolGroup",
          id: "group-early",
          title: "Ran 1 command",
          tools: [{ toolCallId: "call-early", toolName: "run_command", status: "success", target: { summary: "Ran early step" } }],
        },
        { kind: "progress", id: "progress-mid", content: "Now grabbing branch/HEAD." },
        {
          kind: "toolGroup",
          id: "group-latest",
          title: "Ran 1 command",
          tools: [{ toolCallId: "call-latest", toolName: "run_command", status: "success", target: { summary: "Ran latest step" } }],
        },
      ],
    };

    const markup = renderToStaticMarkup(createElement(ToolTimelineBlock, { timeline, streaming: true }));

    // Superseded group: terminal and no longer last -> collapsed, row not rendered…
    expect(markup).not.toContain('data-tool-call-id="call-early"');
    expect(markup).not.toContain("Ran early step");
    // …while its title (and the next thought) stay visible.
    expect(markup).toContain("Now grabbing branch/HEAD.");
    // Latest group: still the most recent item of a streaming turn -> stays open.
    expect(markup).toContain('data-tool-call-id="call-latest"');
    expect(markup).toContain("Ran latest step");
  });

  test("assistant messages render ToolTimelineBlock before clean assistant content", () => {
    const appSource = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
    const timelineRenderIndex = appSource.indexOf("<ToolTimelineBlock");
    const markdownRenderIndex = appSource.indexOf("<StreamingAwareMarkdown");

    expect(timelineRenderIndex).toBeGreaterThan(0);
    expect(markdownRenderIndex).toBeGreaterThan(0);
    expect(timelineRenderIndex).toBeLessThan(markdownRenderIndex);
  });

  test("live assistant content does not fall back across the flushed-progress boundary", () => {
    const appSource = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
    expect(appSource).not.toContain("stripPlanDelimitedRegion(streamingContent) || message.content");
  });
});
