import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { contextRingMetrics } from "../src/components/chat/contextMetrics";
import { buildToolsDrawerItems } from "../src/components/toolsDrawerModel";
import { useChatHistoryStore } from "../src/stores/chatHistoryStore";
import { useSessionUiStore } from "../src/stores/sessionUiStore";

describe("contextRingMetrics", () => {
  test("uses rounded live context percent for label and stroke", () => {
    const metrics = contextRingMetrics(2_434, 115_712);

    expect(metrics.percent).toBe(2);
    expect(metrics.label).toBe("2");
    expect(metrics.strokeDashoffset).toBeCloseTo(66.15, 2);
  });

  test("clamps progress but preserves over-limit label", () => {
    const metrics = contextRingMetrics(150, 100);

    expect(metrics.percent).toBe(150);
    expect(metrics.label).toBe("150");
    expect(metrics.strokeDashoffset).toBe(0);
  });
});

describe("buildToolsDrawerItems", () => {
  test("lists both explicit viewports in the required Tools menu order", () => {
    const items = buildToolsDrawerItems(false);

    expect(items.map((item) => item.title)).toEqual([
      "Task Board",
      "Agentic Viewport",
      "Code Viewport",
      "Project Root",
      "Terminal",
      "Sessions",
    ]);
    expect(items.find((item) => item.title === "Terminal")?.meta).toBe("shell · project workspace");
    expect(items.find((item) => item.title === "Project Root")?.action).toBe("projectRoot");
    expect(items.find((item) => item.title === "Agentic Viewport")?.action).toBe("agentViewport");
    expect(items.find((item) => item.title === "Code Viewport")?.action).toBe("codeViewport");
    expect(items.find((item) => item.title === "Agentic Viewport")?.meta).toBe("task status · tools · reasoning");
    expect(items.find((item) => item.title === "Code Viewport")?.meta).toBe("live diff · preview · logs");
    expect(items.every((item) => item.keyHint === null)).toBe(true);
  });

  test("there is no single ambiguous Viewport action", () => {
    const actions = buildToolsDrawerItems(false).map((item) => item.action);
    expect(actions).not.toContain("viewport");
    expect(actions).toContain("agentViewport");
    expect(actions).toContain("codeViewport");
    expect(buildToolsDrawerItems(false).some((item) => item.title === "Viewport")).toBe(false);
  });

  test("keeps readable shortcut labels only when shortcuts are wired", () => {
    const items = buildToolsDrawerItems(true);

    expect(items.map((item) => item.keyHint)).toEqual([
      "Ctrl+B",
      "Ctrl+\\",
      null,
      null,
      "Ctrl+`",
      "Ctrl+Shift+S",
    ]);
  });
});

describe("chat composer clipboard interactions", () => {
  test("does not wire a context menu clipboard probe on the composer", () => {
    const appSource = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
    const pasteHandlerMatch = appSource.match(/const handlePaste = \(event: ClipboardEvent<HTMLTextAreaElement>\) => \{[\s\S]*?\n  \};/);

    expect(appSource).not.toContain("onContextMenu={");
    expect(appSource).not.toContain("handleContextMenu");
    expect(pasteHandlerMatch?.[0]).toContain('event.clipboardData.getData("text/plain")');
  });
});

describe("chat transcript mode invariants", () => {
  test("all modes render one shared transcript shell without seeded mock copy", () => {
    const appSource = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");

    expect(appSource).not.toContain("review the pending workspace edit");
    expect(appSource).not.toContain("STEP 1: inspect the selected workspace file");
    expect(appSource).not.toContain("No pending diff is waiting for review.");
    expect(appSource).not.toContain("Three discrete tasks on the board.");
    expect(appSource).not.toContain("<CodeDwellerSession />");
    expect(appSource).not.toContain("<ActiveAgenticCavemanSession />");
    expect(appSource).not.toContain("chatState === \"code\"");
    expect(appSource).not.toContain("chatState === \"agentic\"");
    expect(appSource).not.toContain("chatState === \"active\"");
    expect(appSource).not.toContain("variant=\"code\"");
    expect(appSource).not.toContain("variant=\"agentic\"");
    expect(appSource).not.toContain("variant=\"empty\"");
    expect(appSource).not.toContain("CAVEMAN is listening.");
    expect(appSource).toContain("<NewSessionEmptyState />");
    expect(appSource).toContain("function NewSessionEmptyState()");
    expect(appSource).toContain("function RecentSessionChip");

    expect(appSource.match(/<ActiveCavemanSession \/>/g)).toHaveLength(1);
    expect(appSource.match(/<ChatBubble\s/g)).toHaveLength(1);
    expect(appSource).toContain("const messages = useChatHistoryStore((state) => state.messages);");
    expect(appSource).toContain("isEmptySession={messages.length === 0}");
    expect(appSource).toContain('void openPanelDocked("agentViewport");');
    expect(appSource).toContain('void openPanelDocked("codeViewport");');
    expect(appSource).toContain('void openPanelDocked("projectRoot");');
    expect(appSource).toContain('void openPanelDocked("taskBoard");');
    expect(appSource).not.toContain("openSoloDockedPanel");
    expect(appSource).toContain('left-[calc(60px+var(--chat-reflow-left))]');
    expect(appSource).toContain('right-[var(--chat-reflow-right)]');
    expect(appSource).toContain("px-[clamp(16px,4vw,96px)]");
    expect(appSource).toContain("min-w-[560px]");
    expect(appSource).not.toContain('left-[300px] right-[520px]');
    expect(appSource).not.toContain('left-[380px] right-[540px]');
  });

  test("mode changes only touch chat metadata and leave adjacent panel state alone", async () => {
    const chatBefore = useChatHistoryStore.getState();
    const uiBefore = useSessionUiStore.getState();
    const messagesBefore = [
      {
        id: "m-1",
        role: "user",
        content: "hello",
        status: "ready",
        createdAt: 1,
      },
    ];

    try {
      useChatHistoryStore.setState({
        interactionMode: "caveman",
        messages: messagesBefore,
      });

      const panelsBefore = useSessionUiStore.getState().panels;
      await useChatHistoryStore.getState().setInteractionMode("code", { persist: false });

      expect(useChatHistoryStore.getState().interactionMode).toBe("code");
      const messagesAfter = useChatHistoryStore.getState().messages;
      expect(messagesAfter[0]).toEqual(messagesBefore[0]);
      expect(messagesAfter[1]?.status).toBe("notice");
      expect(messagesAfter[1]?.content).toContain("CODE DWELLER");
      expect(messagesAfter[1]?.content).toContain("repo-aware coding agent");
      expect(useSessionUiStore.getState().panels).toEqual(panelsBefore);
    } finally {
      useChatHistoryStore.setState(chatBefore, true);
      useSessionUiStore.setState(uiBefore, true);
    }
  });
});
