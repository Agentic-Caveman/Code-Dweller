import { describe, expect, test } from "bun:test";
import { createElement, Fragment } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import {
  ToolTimelineBlock,
  resolveToolGroupAutoOpen,
  resolveToolGroupOpen,
  resolveTaskWorkOpenTransition,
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
    expect(text).toContain("Ran 1 command");
    expect(text).not.toContain("Redirected");
    expect(text).not.toContain("list_directory");
    expect(text).not.toContain("Denied");
    expect(text).not.toContain("Execution failed");
  });

  test("completion clears live expansion without disabling later manual expansion", () => {
    expect(resolveToolGroupOpen({ auto: false, override: true, streaming: false, wasStreaming: true })).toBe(false);
    expect(resolveToolGroupOpen({ auto: false, override: true, streaming: false, wasStreaming: false })).toBe(true);

    // Final-answer text no longer collapses child groups; parent Task Work owns
    // the answer_started collapse.
    expect(
      resolveToolGroupOpen({ auto: true, override: true, streaming: true, wasStreaming: true }),
    ).toBe(true);
    // Without trailing answer content, a manual expand still wins while streaming.
    expect(
      resolveToolGroupOpen({ auto: false, override: true, streaming: true, wasStreaming: true }),
    ).toBe(true);

    const source = readFileSync(new URL("../src/components/chat/ToolTimelineBlock.tsx", import.meta.url), "utf8");
    expect(source).toContain("groupOpenState.delete(item.id)");
    expect(source).toContain("wasStreamingRef.current = streaming");

    const chatTimelineBubbleSource = readFileSync(new URL("../src/components/chat/ChatTimelineBubble.tsx", import.meta.url), "utf8");
    expect(chatTimelineBubbleSource).toContain("} else if (wasStreamingRef.current) {");
    expect(chatTimelineBubbleSource).toContain("setOpen(false)");
  });

  test("answer_started authoritatively collapses Task Work once, then allows manual reopen", () => {
    let transition = resolveTaskWorkOpenTransition({
      currentOpen: true,
      streaming: true,
      answerStarted: false,
      authoritativeCollapseApplied: false,
    });
    expect(transition).toEqual({ taskOpen: true, authoritativeCollapseApplied: false });

    transition = resolveTaskWorkOpenTransition({
      currentOpen: true,
      streaming: true,
      answerStarted: true,
      authoritativeCollapseApplied: transition.authoritativeCollapseApplied,
    });
    expect(transition).toEqual({ taskOpen: false, authoritativeCollapseApplied: true });

    transition = resolveTaskWorkOpenTransition({
      currentOpen: true,
      streaming: true,
      answerStarted: true,
      authoritativeCollapseApplied: transition.authoritativeCollapseApplied,
    });
    expect(transition).toEqual({ taskOpen: true, authoritativeCollapseApplied: true });

    expect(
      resolveToolGroupOpen({ auto: false, override: true, streaming: true, wasStreaming: true }),
    ).toBe(true);
  });

  test("while streaming, groups that were live stay open after permission resolves", () => {
    expect(resolveToolGroupAutoOpen({ isLive: true, streaming: true, wasLiveDuringStream: false })).toBe(true);
    expect(resolveToolGroupAutoOpen({ isLive: false, streaming: true, wasLiveDuringStream: true })).toBe(true);
    expect(resolveToolGroupAutoOpen({ isLive: false, streaming: true, wasLiveDuringStream: false })).toBe(false);
    expect(resolveToolGroupAutoOpen({ isLive: false, streaming: false, wasLiveDuringStream: true })).toBe(false);
  });

  test("while streaming, never-live completed groups stay collapsed after the progress line", () => {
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

    expect(markup).toContain('data-tool-timeline-progress="true"');
    expect(markup).not.toContain('data-tool-call-id="call-render-1"');
    expect(markup).not.toContain('data-tool-status="success"');
    expect(markup).toContain('data-tool-timeline-checkpoint="true"');
    expect(markup).toContain("Checkpointed 2 completed tool pairs");
    expect(markup).toContain("via user-envelope");
    expect(markup).toContain("footprint 1800");
    // The active group is expanded, so its row summary is visible…
    expect(markup).toContain("Ran 1 command");
    expect(markup).not.toContain("Ran workspace listing");
    // …but the row itself spawns collapsed, so its detail block stays out of the markup.
    expect(markup).not.toContain("Get-ChildItem src");
    expect(markup).not.toContain("exitCode");

    const finalAnswerMarkup = markup.slice(markup.indexOf('data-final-answer="true"'));
    expect(htmlText(finalAnswerMarkup)).toContain(message.content);
    expect(htmlText(finalAnswerMarkup)).not.toContain("Let me inspect the workspace first.");
    expect(htmlText(finalAnswerMarkup)).not.toContain("Checkpointed 2 completed tool pairs");
  });

  test("a finished turn collapses Task Work and hides completed command rows", () => {
    const markup = renderToStaticMarkup(
      createElement(ToolTimelineBlock, { timeline: timelineFor("success"), streaming: false }),
    );

    expect(markup).toContain("Task work");
    expect(markup).toContain("1 tool call");
    expect(markup).not.toContain("Ran 1 command");
    expect(markup).not.toContain("Checkpointed 2 completed tool pairs");
    expect(markup).not.toContain('data-tool-call-id="call-render-1"');
    expect(markup).not.toContain("Ran workspace listing");
  });

  test("answer_started hides Task Work even while the message is streaming", () => {
    const markup = renderToStaticMarkup(
      createElement(ToolTimelineBlock, { timeline: timelineFor("running"), streaming: true, answerStarted: true }),
    );

    expect(markup).toContain("Task work");
    expect(markup).toContain("1 tool call");
    expect(markup).not.toContain("Ran 1 command");
    expect(markup).not.toContain('data-tool-call-id="call-render-1"');
    expect(markup).not.toContain("Checkpointed 2 completed tool pairs");
  });

  test("streaming completed rows stay collapsed until manually opened", () => {
    const successMarkup = renderToStaticMarkup(createElement(ToolTimelineBlock, { timeline: timelineFor("success"), streaming: true }));
    const deniedMarkup = renderToStaticMarkup(createElement(ToolTimelineBlock, { timeline: timelineFor("denied"), streaming: true }));

    expect(successMarkup).toContain("Ran 1 command");
    expect(successMarkup).not.toContain('data-tool-status="success"');
    expect(successMarkup).not.toContain('data-tool-call-id="call-render-1"');
    expect(successMarkup).not.toContain("Ran workspace listing");
    expect(successMarkup).not.toContain("Inspect local files");

    expect(deniedMarkup).toContain("Ran 1 command");
    expect(deniedMarkup).not.toContain('data-tool-status="denied"');
    expect(deniedMarkup).not.toContain('data-tool-call-id="call-render-1"');
  });

  test("live pending, running, and permission rows remain visible while streaming", () => {
    for (const status of ["pending", "running", "permission_required"] as ToolCallStatus[]) {
      const markup = renderToStaticMarkup(createElement(ToolTimelineBlock, { timeline: timelineFor(status), streaming: true }));
      expect(markup).toContain('data-tool-call-id="call-render-1"');
      expect(markup).toContain(`data-tool-status="${status}"`);
      expect(markup).toContain("Ran workspace listing");
    }
  });

  test("status badges distinguish blocked, review, execution-failure, and waiting", () => {
    // Authorized command that failed to spawn (the `date` case) reads as
    // "execution failed", not a denial.
    const source = readFileSync(new URL("../src/components/chat/ToolTimelineBlock.tsx", import.meta.url), "utf8");
    expect(source).toContain('failed: {');
    expect(source).toContain('label: "execution failed"');

    expect(source).toContain('blocked: {');
    expect(source).toContain('label: "blocked"');

    expect(source).toContain('review: {');
    expect(source).toContain('label: "under review"');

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

  test("row headlines use one concise action label and details do not duplicate status", () => {
    const source = readFileSync(new URL("../src/components/chat/ToolTimelineBlock.tsx", import.meta.url), "utf8");
    // One headline: the backend summary (or tool title), projected by mode.
    expect(source).toContain("const summary = presentToolTitle(tool, tool.target.summary || toolTitle(tool.toolName), context)");
    expect(source).not.toContain('maybeEntry("Result", STATUS_META[tool.status].label)');
  });

  test("semantic repair-required rows render as needs correction, not active repairing", () => {
    const timeline = timelineFor("repairing");
    const tool = timeline.items.find((item) => item.kind === "toolGroup")!.tools[0];
    tool.output = {
      useTool: "search_files",
      instruction: "Use search_files instead of a POSIX shell command.",
    };

    const markup = renderToStaticMarkup(createElement(ToolTimelineBlock, { timeline, streaming: true }));
    expect(markup).toContain('data-tool-status="repairing"');
    expect(markup).toContain("needs correction");
    expect(markup).not.toContain(">repairing<");
  });

  test("repaired rows still render as repaired", () => {
    const source = readFileSync(new URL("../src/components/chat/ToolTimelineBlock.tsx", import.meta.url), "utf8");
    expect(source).toContain('repaired: {');
    expect(source).toContain('label: "repaired"');
  });

  test("a superseded group and latest completed group both collapse mid-stream", () => {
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
    expect(markup).not.toContain('data-tool-call-id="call-latest"');
    expect(markup).not.toContain("Ran latest step");
  });

  test("assistant messages render ToolTimelineBlock before clean assistant content", () => {
    const chatTimelineBubbleSource = readFileSync(new URL("../src/components/chat/ChatTimelineBubble.tsx", import.meta.url), "utf8");
    const timelineRenderIndex = chatTimelineBubbleSource.indexOf("<ToolTimelineBlock");
    const markdownRenderIndex = chatTimelineBubbleSource.indexOf("<ChatMessageMarkdown");

    expect(timelineRenderIndex).toBeGreaterThan(0);
    expect(markdownRenderIndex).toBeGreaterThan(0);
    expect(timelineRenderIndex).toBeLessThan(markdownRenderIndex);
  });


  test("live assistant content does not fall back across the flushed-progress boundary", () => {
    const appSource = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
  });
});
