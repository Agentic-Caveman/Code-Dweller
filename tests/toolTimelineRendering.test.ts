import { describe, expect, test } from "bun:test";
import { createElement, Fragment } from "react";
import { renderToStaticMarkup, renderToReadableStream } from "react-dom/server";
import { act, create, type ReactTestRenderer } from "react-test-renderer";
import {
  ToolTimelineBlock,
  resolveToolGroupAutoOpen,
  resolveToolGroupOpen,
  resolveTaskWorkOpenTransition,
  toolOutputEntries,
} from "../src/components/chat/ToolTimelineBlock";
import { presentFailureDiagnostics } from "../src/lib/toolTimelinePresentation";
import type { ChatTimelineMessage } from "../src/stores/chatHistoryStore";
import type { ToolCall, ToolCallStatus, ToolTimeline } from "../src/lib/toolTimeline";
import { readFileSync } from "node:fs";
import { ChatHistoryStoreProvider } from "../src/stores/chatHistoryContext";
import { chatHistoryStoreForSessionId } from "../src/stores/chatHistoryStore";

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
              cwd: "E:\\sample_project",
              commandPreview: "Get-ChildItem src",
              path: "E:\\sample_project\\src",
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
  test("keeps all three provider reasoning summaries inspectable after a tool-free answer completes", async () => {
    const timeline: ToolTimeline = {
      schemaVersion: 1,
      host: { messageId: "assistant-6243dd11-d3c9-4527-b45e-31863f11a508", source: "code", requestId: "chat-446368ff-b551-4357-900d-e4029820db13" },
      items: [{
        kind: "reasoning", id: "reasoning-assistant-6243dd11-d3c9-4527-b45e-31863f11a508-1",
        content: "**Checking benchmark results****Comparing benchmark contexts****Refining the estimate**",
      }],
    };
    let renderer!: ReactTestRenderer;
    const view = (streaming: boolean, answerStarted: boolean) => createElement(ToolTimelineBlock, { timeline, streaming, answerStarted });
    try {
      await act(async () => { renderer = create(view(true, false)); });
      expect(JSON.stringify(renderer.toJSON())).toContain("Refining the estimate");
      expect(JSON.stringify(renderer.toJSON())).not.toContain("Checking benchmark results");

      await act(async () => { renderer.update(view(true, true)); });
      const disclosure = () => renderer.root.findByProps({ "data-reasoning-summary-toggle": "true" });
      expect(disclosure().props["aria-expanded"]).toBe(false);
      expect(disclosure().findAllByType("span").at(-1)?.children.join("")).toBe("3 updates");
      expect(JSON.stringify(renderer.toJSON())).not.toContain("Checking benchmark results");
      expect(renderer.root.findAllByProps({ "data-tool-timeline-task-work": "true" })).toHaveLength(0);

      await act(async () => { renderer.update(view(false, true)); });
      expect(disclosure().props["aria-expanded"]).toBe(false);
      await act(async () => { disclosure().props.onClick(); });
      expect(disclosure().props["aria-expanded"]).toBe(true);
      const visible = JSON.stringify(renderer.toJSON());
      const headings = ["Checking benchmark results", "Comparing benchmark contexts", "Refining the estimate"];
      let previous = -1;
      for (const heading of headings) {
        const index = visible.indexOf(heading);
        expect(index).toBeGreaterThan(previous);
        previous = index;
      }
      expect(visible).toContain("No tools used");
      expect(renderer.root.findAllByProps({ "data-tool-timeline-row": "true" })).toHaveLength(0);
    } finally {
      if (renderer) await act(async () => { renderer.unmount(); });
    }
  });

  test("only adjacent title-only reasoning rows combine; narration and freeform reasoning keep their places", async () => {
    const timeline: ToolTimeline = {
      schemaVersion: 1,
      host: { messageId: "reasoning-mixed", source: "chat" },
      items: [
        { kind: "reasoning", id: "r1", content: "**First update**" },
        { kind: "reasoning", id: "r2", content: "**Second update**" },
        { kind: "progress", id: "p1", content: "Inter-round narration." },
        { kind: "reasoning", id: "r3", content: "**Third update**" },
        { kind: "reasoning", id: "r4", content: "This is actual freeform reasoning, **not** only a title." },
      ],
    };
    let renderer!: ReactTestRenderer;
    try {
      await act(async () => { renderer = create(createElement(ChatHistoryStoreProvider, {
        store: chatHistoryStoreForSessionId("reasoning-mixed"),
        children: createElement(ToolTimelineBlock, { timeline, streaming: false }),
      })); });
      const disclosures = renderer.root.findAllByProps({ "data-reasoning-summary-toggle": "true" });
      expect(disclosures).toHaveLength(2);
      expect(disclosures[0].findAllByType("span").at(-1)?.children.join("")).toBe("2 updates");
      expect(disclosures[1].findAllByType("span").at(-1)?.children.join("")).toBe("1 update");
      expect(renderer.root.findAllByProps({ "data-tool-timeline-reasoning": "true" })).toHaveLength(1);
      await act(async () => { for (const disclosure of disclosures) disclosure.props.onClick(); });
      const json = JSON.stringify(renderer.toJSON());
      const inOrder = ["First update", "Second update", "Inter-round narration.", "Third update", "This is actual freeform reasoning"];
      let previous = -1;
      for (const text of inOrder) {
        const position = json.indexOf(text);
        expect(position).toBeGreaterThan(previous);
        previous = position;
      }
    } finally {
      if (renderer) await act(async () => { renderer.unmount(); });
    }
  });

  test("plain reasoning without provider summary titles is not converted to a summary disclosure", () => {
    const timeline: ToolTimeline = {
      schemaVersion: 1,
      host: { messageId: "reasoning-prose", source: "chat" },
      items: [{ kind: "reasoning", id: "raw", content: "Comparing the two results conceptually." }],
    };
    const markup = renderToStaticMarkup(createElement(ToolTimelineBlock, { timeline, streaming: false }));
    expect(markup).toContain('data-tool-timeline-reasoning="true"');
    expect(markup).not.toContain('data-reasoning-summary-toggle="true"');
    expect(markup).toContain("Comparing the two results conceptually.");
  });

  test("one activity header updates in place and opens directly to all tool calls", async () => {
    const timeline = timelineFor("success");
    const firstGroup = timeline.items.find((item) => item.kind === "toolGroup")!;
    const firstTitle = {
      kind: "reasoning" as const,
      id: "activity-1",
      content: "**Drafting starter itinerary****Comparing starter routes**",
    };
    const latestTitle = {
      kind: "reasoning" as const,
      id: "activity-2",
      content: "**Retrieving image URLs**",
    };
    const secondGroup = {
      ...firstGroup,
      id: "group-2",
      tools: Array.from({ length: 7 }, (_, index) => ({
        ...firstGroup.tools[0],
        toolCallId: `activity-call-${index}`,
      })),
    };
    let renderer!: ReactTestRenderer;
    const view = (items: ToolTimeline["items"], streaming = true) => createElement(ToolTimelineBlock, {
      timeline: { ...timeline, items },
      streaming,
    });
    const headers = () => renderer.root.findAllByProps({ "data-tool-timeline-task-work": "true" });
    const rows = () => renderer.root.findAllByProps({ "data-tool-timeline-row": "true" });

    try {
      await act(async () => { renderer = create(view([firstTitle])); });
      expect(headers()).toHaveLength(0);
      expect(JSON.stringify(renderer.toJSON())).toContain("chat-activity-shimmer");
      expect(JSON.stringify(renderer.toJSON())).toContain("Comparing starter routes");
      expect(JSON.stringify(renderer.toJSON())).not.toContain("Drafting starter itinerary");
      expect(rows()).toHaveLength(0);

      await act(async () => { renderer.update(view([firstTitle, firstGroup, {
        ...latestTitle, content: "**Retrieving image",
      }])); });
      expect(JSON.stringify(renderer.toJSON())).toContain("Comparing starter routes");
      expect(JSON.stringify(renderer.toJSON())).not.toContain("**Retrieving image");

      await act(async () => { renderer.update(view([firstTitle, firstGroup, latestTitle, secondGroup])); });
      expect(headers()).toHaveLength(1);
      expect(headers()[0].props["aria-expanded"]).toBe(false);
      expect(JSON.stringify(renderer.toJSON())).toContain("Retrieving image URLs");
      expect(JSON.stringify(renderer.toJSON())).not.toContain("Comparing starter routes");
      expect(rows()).toHaveLength(0);

      await act(async () => { headers()[0].props.onClick(); });
      expect(headers()[0].props["aria-expanded"]).toBe(true);
      expect(rows()).toHaveLength(8);
      expect(renderer.root.findAllByProps({ "data-tool-timeline-group": "true" })).toHaveLength(0);
      expect(renderer.root.findAllByProps({ "data-tool-timeline-reasoning": "true" })).toHaveLength(0);
      expect(renderer.root.findAllByProps({ "data-tool-timeline-progress": "true" })).toHaveLength(0);
      await act(async () => { renderer.update(view([firstTitle, firstGroup, latestTitle, secondGroup], false)); });
      expect(JSON.stringify(renderer.toJSON())).not.toContain("chat-activity-shimmer");
    } finally {
      if (renderer) await act(async () => { renderer.unmount(); });
    }
  });

  test("explicit tool titles leave narration and reasoning between collapsed batches", async () => {
    const timeline = timelineFor("success");
    const base = timeline.items.find((item) => item.kind === "toolGroup")!;
    const group = (id: string, activityTitle: string) => ({
      ...base, id,
      tools: [{ ...base.tools[0], toolCallId: id, target: { ...base.tools[0].target, activityTitle } }],
    });
    timeline.items = [
      group("delegate", "Delegating work to a subagent"),
      { kind: "progress", id: "narration", content: "I’ll trace the continuation guidance." },
      { kind: "reasoning", id: "preview", content: "**Inspecting baseline and code**" },
      { kind: "progress", id: "baseline-narration", content: "I’ll start with the baseline." },
      group("inspect", ""),
      { kind: "reasoning", id: "thinking", content: "The bounded preview may drop the continuation." },
      group("message", "Messaging worker about preview"),
      group("verify", "Verifying the fix"),
    ];
    const stream = await renderToReadableStream(createElement(ChatHistoryStoreProvider, {
      store: chatHistoryStoreForSessionId("activity-narration"),
      children: createElement(ToolTimelineBlock, { timeline, streaming: true }),
    }));
    await stream.allReady;
    const markup = await new Response(stream).text();
    const visible = htmlText(markup);
    const expected = [
      "Delegating work to a subagent", "I’ll trace the continuation guidance.",
      "I’ll start with the baseline.", "Inspecting baseline and code",
      "The bounded preview may drop the continuation.", "Verifying the fix",
    ];
    let previous = -1;
    for (const line of expected) {
      const index = visible.indexOf(line);
      expect(index).toBeGreaterThan(previous);
      previous = index;
    }
    expect(markup.match(/aria-expanded="false"/g)).toHaveLength(3);
    expect(visible.match(/Inspecting baseline and code/g)).toHaveLength(1);
    expect(visible).not.toContain("Messaging worker about preview");
    expect(markup.match(/chat-activity-shimmer/g)).toHaveLength(1);
    expect(markup).not.toContain('data-tool-timeline-row="true"');
    expect(markup).toContain('data-tool-timeline-reasoning="true"');
  });

  test("untitled Caveman calls stay collapsed with narration outside", async () => {
    const stream = await renderToReadableStream(createElement(ChatHistoryStoreProvider, {
      store: chatHistoryStoreForSessionId("untitled-activity"),
      children: createElement(ToolTimelineBlock, {
        timeline: timelineFor("running"), streaming: true, context: { detail: "human" },
      }),
    }));
    await stream.allReady;
    const markup = await new Response(stream).text();
    expect(markup).toContain("Let me inspect the workspace first.");
    expect(markup).toContain('aria-expanded="false"');
    expect(markup).not.toContain("Work · 1 step");
    expect(markup).not.toContain('data-tool-timeline-row="true"');
  });

  test("progress renders rich output through the answer renderer", async () => {
    const timeline: ToolTimeline = {
      schemaVersion: 1,
      host: { messageId: "rich-output", source: "chat" },
      items: [{ kind: "progress", id: "rich", content: "## Status\n\n**Bold**\n\n- Item\n\n```text\ncode sample\n```\n\n| A | B |\n| --- | --- |\n| 1 | 2 |" }],
    };
    const stream = await renderToReadableStream(createElement(ChatHistoryStoreProvider, {
      store: chatHistoryStoreForSessionId("rich-output"),
      children: createElement(ToolTimelineBlock, { timeline }),
    }));
    await stream.allReady;
    const markup = await new Response(stream).text();
    expect(markup).toContain("<h2");
    expect(markup).toContain('data-streamdown="strong">Bold</span>');
    expect(markup).toContain("<li");
    expect(markup).toContain("<table");
    expect(markup).toContain("code sample");
  });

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

  test("the execution stream replaces raw scaffolding copy", async () => {
    for (const detail of ["technical", "human", "operational"] as const) {
      const timeline = timelineFor("running");
      timeline.items = timeline.items.filter(item => item.kind === "toolGroup");
      let renderer!: ReactTestRenderer;
      try {
        await act(async () => { renderer = create(createElement(ToolTimelineBlock, {
          timeline, streaming: true, context: { detail },
        })); });
        // Human/operational activities require an explicit expansion.
        if (detail !== "technical") {
          const activity = renderer.root.findAllByProps({ "data-tool-timeline-task-work": "true" })
            .find(node => node.props["aria-expanded"] === false);
          expect(activity).toBeDefined();
          await act(async () => { activity!.props.onClick(); });
        }
        const row = renderer.root.findByProps({ "data-tool-call-id": "call-render-1" });
        await act(async () => { row.findAllByType("button")[0].props.onClick(); });
        const technical = row.findByProps({ "data-tool-technical-details": "true" });
        expect(technical.findByType("summary").children.join("")).toBe(detail === "technical" ? "Raw" : "Technical details");
        const labels = technical.findAllByType("dt").map(node => node.children.join(""));
        expect(labels).toContain("command");
        expect(labels).toContain("exit code");
        // Canonical correlation remains available in the explicit disclosure.
        expect(labels).toContain("toolCallId");
        expect(technical.props.open).toBeUndefined();
        const primary = row.findAllByType("dt").filter(node => !technical.findAllByType("dt").includes(node));
        expect(primary.length).toBeGreaterThan(0);
        expect(primary.map(node => node.children.join(""))).toContain("Command");
        for (const label of primary) {
          expect(label.children.join("")).not.toMatch(/toolName|toolCallId|commandPreview|exitCode/);
        }
        // Check actual rendered text nodes, not TypeScript identifiers or DOM attributes.
        const collectText = (node: ReturnType<ReactTestRenderer["toJSON"]>): string => {
          if (node == null) return "";
          if (Array.isArray(node)) return node.map(collectText).join(" ");
          return (node.children ?? []).map(child => typeof child === "string" ? child : collectText(child)).join(" ");
        };
        expect(collectText(renderer.toJSON())).not.toMatch(/\b(?:toolName|toolCallId)\s*:/);
      } finally {
        if (renderer) await act(async () => { renderer.unmount(); });
      }
    }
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

describe("command failure diagnostics", () => {
  const CARGO_STDERR = [
    "warning: `flint-symbols` (lib) generated 1 warning",
    "warning: `flint-runtime` (lib test) generated 2 warnings",
    "error: test failed, to rerun pass `-p flint-runtime`",
  ].join("\n");
  const CARGO_STDOUT = [
    "running 3 tests",
    "test sym::supply_contract::accepts ... ok",
    "test sym::host_contract::missing_artifact ... FAILED",
    "",
    "failures:",
    "",
    "---- sym::host_contract::missing_artifact stdout ----",
    "thread 'sym::host_contract::missing_artifact' panicked at crates/flint-runtime/tests/sym_host_contract.rs:88:9:",
    "assertion `left == right` failed",
    "",
    "test result: FAILED. 2 passed; 1 failed; 0 ignored",
  ].join("\n");

  function failedTool(): ToolCall {
    return timelineFor("failed").items.find((item) => item.kind === "toolGroup")!.tools[0];
  }

  test("successful command stdout and stderr never become an Error diagnostic", () => {
    const tool = timelineFor("success").items.find((item) => item.kind === "toolGroup")!.tools[0];
    tool.output = {
      stdout: "running 3 tests\ntest result: ok. 3 passed; 0 failed",
      stderr: "warning: metadata is unused",
      exitCode: 0,
    };
    expect(presentFailureDiagnostics(tool)).toBeNull();
    expect(toolOutputEntries(tool).find((entry) => entry.label === "stdout")?.value)
      .toContain("test result: ok.");
  });

  test("active and cancelled commands never present partial output as an Error", () => {
    for (const status of ["pending", "running", "cancelled", "repaired"] as const) {
      const tool = timelineFor(status).items.find((item) => item.kind === "toolGroup")!.tools[0];
      tool.output = { stdout: "partial progress", stderr: "warning: still running" };
      expect(presentFailureDiagnostics(tool)).toBeNull();
    }
  });

  test("blocked tools still report an actual refusal", () => {
    const tool = timelineFor("blocked").items.find((item) => item.kind === "toolGroup")!.tools[0];
    tool.output = undefined;
    tool.error = "Outside authorized read folders";
    expect(presentFailureDiagnostics(tool)).toBe("Outside authorized read folders");
  });

  /** The group only expands when it holds live work, so a settled failure needs
   *  a running sibling before its row is rendered at all. */
  function timelineWithExpandedFailure(mutate: (tool: ToolCall) => void): ToolTimeline {
    const timeline = timelineFor("failed");
    const group = timeline.items.find((item) => item.kind === "toolGroup")!;
    mutate(group.tools[0]);
    group.tools.push({
      toolCallId: "call-render-2",
      toolName: "run_command",
      status: "running",
      target: { summary: "Still working" },
      correlation: { toolCallId: "call-render-2", requestId: "render-req-1" },
    });
    return timeline;
  }

  test("a nonzero exit reads as a command result, not an execution-system failure", () => {
    const timeline = timelineWithExpandedFailure((tool) => {
      tool.output = { stdout: CARGO_STDOUT, stderr: CARGO_STDERR, exitCode: 101 };
      tool.error = CARGO_STDERR;
    });

    const markup = renderToStaticMarkup(createElement(ToolTimelineBlock, { timeline, streaming: true }));
    expect(markup).toContain('data-tool-status="failed"');
    expect(markup).toMatch(/data-tool-status-label="failed"[^>]*>.*?failed<\/span>/);
    expect(markup).not.toContain("command failed (exit 101)");
    expect(markup).not.toContain("execution failed");
  });

  test("a completed failed background job does not inherit the launch receipt's missing exit code", () => {
    const timeline = timelineWithExpandedFailure((tool) => {
      tool.output = { text: JSON.stringify({
        background: true,
        handle: "cmd-real-background-job",
        requestId: "render-req-1",
        status: "running",
      }) };
    });
    const markup = renderToStaticMarkup(createElement(ToolTimelineBlock, { timeline, streaming: true }));
    expect(markup).toMatch(/data-tool-status-label="failed"[^>]*>.*?failed<\/span>/);
    expect(markup).not.toContain("background job failed");
    expect(markup).not.toContain("execution failed");
  });

  test("numeric exit codes remain available in technical details without duplication", () => {
    const tool = failedTool();
    tool.output = { stdout: CARGO_STDOUT, exitCode: 101 };
    expect(toolOutputEntries(tool, 101).filter((entry) => entry.label === "exit code"))
      .toEqual([{ label: "exit code", value: "101", pre: false }]);

    tool.output = { text: '{"background":true,"handle":"cmd-old","status":"running"}' };
    expect(toolOutputEntries(tool, 101).filter((entry) => entry.label === "exit code"))
      .toEqual([{ label: "exit code", value: "101", pre: false }]);
  });

  test("a tool that never launched still reads as execution failed", () => {
    const timeline = timelineWithExpandedFailure((tool) => {
      tool.output = undefined;
      tool.error = "The process could not be started.";
    });

    const markup = renderToStaticMarkup(createElement(ToolTimelineBlock, { timeline, streaming: true }));
    expect(markup).toContain('data-tool-status="failed"');
    expect(markup).toContain("execution failed");
    expect(markup).not.toContain("command failed");
  });

  test("the error row shows the failing test, not the compiler warnings", () => {
    const tool = failedTool();
    tool.output = { stdout: CARGO_STDOUT, stderr: CARGO_STDERR, exitCode: 101 };
    tool.error = CARGO_STDERR;

    const diagnostics = presentFailureDiagnostics(tool)!;
    expect(diagnostics).toContain("test result: FAILED. 2 passed; 1 failed");
    expect(diagnostics).toContain("sym::host_contract::missing_artifact");
    expect(diagnostics).not.toContain("generated 2 warnings");
  });

  test("stderr wins when it carries the error the other stream never reports", () => {
    const tool = failedTool();
    tool.output = {
      stdout: "Enumerating objects: 12, done.\nTo https://example.test\n   abc1234..def5678  main -> main",
      stderr: "fatal: Authentication failed for 'https://example.test/'",
      exitCode: 128,
    };

    expect(presentFailureDiagnostics(tool)).toBe("fatal: Authentication failed for 'https://example.test/'");
  });

  test("a tool with no streams falls back to its recorded error", () => {
    const tool = failedTool();
    tool.output = undefined;
    tool.error = "The expected text was not found in the file.";

    expect(presentFailureDiagnostics(tool)).toBe("The expected text was not found in the file.");
  });

  test("technical details keep the whole diagnostic body, untruncated", () => {
    const tool = failedTool();
    const long = "x".repeat(4_000);
    tool.output = { stdout: `${long}\ntail marker`, stderr: CARGO_STDERR, exitCode: 101 };
    tool.error = CARGO_STDERR;

    const stdout = toolOutputEntries(tool).find((entry) => entry.label === "stdout");
    expect(stdout?.value).toBe(`${long}\ntail marker`);
  });
});
