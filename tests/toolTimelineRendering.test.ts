import { describe, expect, test } from "bun:test";
import { createElement, Fragment } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { ToolTimelineBlock } from "../src/components/chat/ToolTimelineBlock";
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
    ],
  };
}

describe("ToolTimelineBlock rendering", () => {
  test("renders progress before one tool row and leaves the final answer separate", () => {
    const message: ChatTimelineMessage = {
      id: "assistant-render-1",
      role: "assistant",
      content: "The workspace contains the chat UI and timeline assembler.",
      status: "ready",
      createdAt: 1,
      toolTimeline: timelineFor("success"),
    };

    const markup = renderToStaticMarkup(
      createElement(
        Fragment,
        null,
        createElement(ToolTimelineBlock, { timeline: message.toolTimeline }),
        createElement("div", { "data-final-answer": "true" }, message.content),
      ),
    );

    expect(markup.indexOf('data-tool-timeline-progress="true"')).toBeLessThan(markup.indexOf('data-tool-call-id="call-render-1"'));
    expect(markup.match(/data-tool-call-id="call-render-1"/g)).toHaveLength(1);
    expect(markup).toContain('data-tool-status="success"');
    expect(markup).toContain("E:\\code_dweller_tauri_dev");
    expect(markup).toContain("Get-ChildItem src");
    expect(markup).toContain("https://example.test/docs");
    expect(markup).toContain("tool timeline renderer");
    expect(markup).toContain("src\\App.tsx");
    expect(markup).toContain("warning: trimmed");
    expect(markup).toContain("exitCode");
    expect(markup).toContain("matchCount");
    expect(markup).toContain("entryCount");

    const finalAnswerMarkup = markup.slice(markup.indexOf('data-final-answer="true"'));
    expect(htmlText(finalAnswerMarkup)).toContain(message.content);
    expect(htmlText(finalAnswerMarkup)).not.toContain("Let me inspect the workspace first.");
  });

  test("renders permission-gated success and denied terminal rows without duplicate rows", () => {
    const successMarkup = renderToStaticMarkup(createElement(ToolTimelineBlock, { timeline: timelineFor("success") }));
    const deniedMarkup = renderToStaticMarkup(createElement(ToolTimelineBlock, { timeline: timelineFor("denied") }));

    expect(successMarkup).toContain('data-tool-status="success"');
    expect(successMarkup.match(/data-tool-call-id="call-render-1"/g)).toHaveLength(1);
    expect(successMarkup).toContain("Inspect local files");
    expect(successMarkup).toContain("Reads project files only.");
    expect(successMarkup).toContain("The tool needs to list source files.");

    expect(deniedMarkup).toContain('data-tool-status="denied"');
    expect(deniedMarkup.match(/data-tool-call-id="call-render-1"/g)).toHaveLength(1);
  });

  test("assistant messages render ToolTimelineBlock before clean assistant content", () => {
    const appSource = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
    const timelineRenderIndex = appSource.indexOf("<ToolTimelineBlock timeline={message.toolTimeline}");
    const markdownRenderIndex = appSource.indexOf("<ChatMarkdown content={liveContent}");

    expect(timelineRenderIndex).toBeGreaterThan(0);
    expect(markdownRenderIndex).toBeGreaterThan(0);
    expect(timelineRenderIndex).toBeLessThan(markdownRenderIndex);
  });
});
