import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { contextRingMetrics } from "../src/components/chat/contextMetrics";
import { modelVisibleContextTokens, resolveContextProjection } from "../src/components/chat/contextOccupancy";
import type { TokenCountPayload } from "../src/ipc/inference";
import { buildWorkstationMenuItems } from "../src/components/workstationMenuModel";
import { createChatHistoryStore } from "../src/stores/chatHistoryStore";
import { useSessionUiStore } from "../src/stores/sessionUiStore";
import {
  CONTEXT_MENU_GAP,
  clampMeasuredMenuPosition,
  getPortalCoordinateSystem,
  getVisualViewportBounds,
  normalizeViewportCoordinates,
} from "../src/utils/contextMenuGeometry";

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

describe("the one occupancy meter (canonical: no second working-request row)", () => {
  const payload = (overrides: Partial<TokenCountPayload>): TokenCountPayload => ({
    current: 0,
    max: 200_000,
    context_size: 20_000,
    frontier_cost_usd: 0,
    ...overrides,
  });

  test("an active working request raises the one meter above the retained figure", () => {
    // 20k retained, a 30k tool result in flight: the meter reads the
    // model-visible working context (50k = 25%), not just the retained 10%.
    const view = resolveContextProjection(
      payload({
        live_request: {
          active: true,
          tokens: 50_000,
          peakTokens: 50_000,
          continuityMode: "replaceTools",
        },
      }),
    );
    expect(view?.used).toBe(50_000);
    expect(view?.percent).toBe(25);
  });

  test("the continuity mode no longer changes the meter: one quantity, one row", () => {
    // The old UI displayed "kept" vs "reclaimed" as different second-row
    // semantics; the meter itself is the same quantity either way.
    const kept = resolveContextProjection(
      payload({
        context_size: 3_390,
        max: 272_000,
        live_request: { active: true, tokens: 22_430, peakTokens: 22_430, continuityMode: "fullTranscript" },
      }),
    );
    expect(kept?.used).toBe(22_430);
    expect(kept?.percent).toBe(8);
  });

  test("a checkpoint drop settles the meter at the retained figure, not below", () => {
    // The 80% -> 12% transition that previously read as the meter
    // malfunctioning: max(retained, current working request) keeps the meter
    // at what the model can actually see (20k retained, 8k collapsed request).
    const checkpointed = payload({
      live_request: {
        active: true,
        tokens: 24_000,
        peakTokens: 160_000,
        checkpointFrom: 160_000,
        checkpointTo: 24_000,
      },
    });
    expect(modelVisibleContextTokens(checkpointed)).toBe(24_000);
  });

  test("an idle turn reads exactly the retained figure", () => {
    const view = resolveContextProjection(
      payload({ live_request: { active: false, tokens: 0, peakTokens: 160_000 } }),
    );
    expect(view?.used).toBe(20_000);
    expect(view?.percent).toBe(10);
  });
});

describe("buildWorkstationMenuItems", () => {
  test("carries the destinations the Tools drawer gave up, and no duplicate Browser", () => {
    const items = buildWorkstationMenuItems(true);

    expect(items.map((item) => item.title)).toEqual([
      "New session panel",
      "Artifacts",
      "Project Folder",
      "Terminal",
      "Cave Painting",
    ]);
    // Browser already has a dedicated top-right control.
    expect(items.map((item) => item.action)).not.toContain("browser");
    expect(items.find((item) => item.title === "Project Folder")?.action).toBe("projectRoot");
    expect(items.find((item) => item.title === "Cave Painting")?.keyHint).toBe("Ctrl+Alt+P");
    expect(buildWorkstationMenuItems(false).find((item) => item.title === "Terminal")?.keyHint).toBe(null);
  });
});

describe("chat composer clipboard interactions", () => {
  test("does not wire a context menu clipboard probe on the composer", () => {
    const appSource = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
    // The handler is typed against the DOM ClipboardEvent (globalThis) because
    // it is wired through a ref, not a React div prop; it hoists clipboardData
    // into a local before reading plain text.
    const pasteHandlerMatch = appSource.match(/const handlePaste = \(event: globalThis\.ClipboardEvent\) => \{[\s\S]*?\n  \};/);
    // Scoped to the composer editable container; the shared provider owns right-clicks.
    const composerEditable = appSource.match(/<ChatComposerEditor\s+ref=\{composerRef\}[\s\S]*?\/>/)?.[0] ?? "";

    expect(composerEditable).not.toContain("onContextMenu={");
    expect(appSource).not.toContain("handleContextMenu");
    expect(pasteHandlerMatch?.[0]).toContain('getData("text/plain")');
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
    expect(appSource).toContain("<NewSessionEmptyState contentLeft={contentLeft} />");
    expect(appSource).toContain("function NewSessionEmptyState({ contentLeft");
    expect(appSource).toContain("function RecentSessionChip");

    expect(appSource.match(/<ActiveCavemanSession\b/g)).toHaveLength(1);
    expect(appSource.match(/<ChatBubble\s/g)).toHaveLength(1);
    expect(appSource).toContain("const chatStore = useChatHistoryStoreForSurface();");
    expect(appSource).toContain("isEmptySession={messages.length === 0}");
    // Main-agent multiplicity is ordinary workstation composition now. The old
    // fixed two-column Dual Session branch must not come back: the compact
    // control creates another normal session surface instead.
    expect(appSource).toContain("function SessionWorkspaceLayout");
    // The bare "+" became an overflow menu; adding a session panel is one of
    // its items rather than the only thing the control could do.
    expect(appSource).toContain("function WorkstationMenuControl");
    expect(appSource).toContain("data-workstation-menu-action");
    expect(appSource).toContain("data-workstation-menu-toggle");
    expect(appSource).toContain("createSessionInWorkstation()");
    expect(appSource).not.toContain("function DualSessionLayout");
    expect(appSource).not.toContain("data-dual-session");
    expect(appSource).not.toContain("DUAL SESSION");
    expect(appSource).toContain("<ChatHistoryStoreProvider store={chatStore}>");
    // Opening a mode no longer creates panels as a side effect. Panels are
    // session-owned and appear when the user selects them (or accepts a plan).
    expect(appSource).not.toContain('void openPanelDocked("viewport");');
    expect(appSource).not.toContain('void openPanelDocked("projectRoot");');
    expect(appSource).not.toContain('void openPanelDocked("agents");');
    expect(appSource).not.toContain("openSoloDockedPanel");
    expect(appSource).toContain('var(--chat-reflow-left)');
    expect(appSource).toContain('right-[var(--chat-reflow-right)]');
    expect(appSource).toContain("px-[clamp(16px,4vw,96px)]");
    expect(appSource).toContain("min-w-0");
    expect(appSource).toContain("ResizeObserver");
    expect(appSource).toContain("data-composer-control-row");
    expect(appSource).not.toContain('left-[300px] right-[520px]');
    expect(appSource).not.toContain('left-[380px] right-[540px]');
  });

  test("mode changes only touch chat metadata and leave adjacent panel state alone", async () => {
    const chatStore = createChatHistoryStore();
    const chatBefore = chatStore.getState();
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
      chatStore.setState({
        interactionMode: "caveman",
        messages: messagesBefore,
      });

      const panelsBefore = useSessionUiStore.getState().panels;
      await chatStore.getState().setInteractionMode("code", { persist: false });

      expect(chatStore.getState().interactionMode).toBe("code");
      const messagesAfter = chatStore.getState().messages;
      expect(messagesAfter[0]).toEqual(messagesBefore[0]);
      // A mode switch used to inject an assistant-shaped banner into the
      // transcript. It no longer writes anything: the composer carries the
      // mode, and the conversation stays the conversation.
      expect(messagesAfter).toHaveLength(messagesBefore.length);
      expect(messagesAfter.some((message) => message.status === "notice")).toBe(false);
      expect(useSessionUiStore.getState().panels).toEqual(panelsBefore);
    } finally {
      chatStore.setState(chatBefore, true);
      useSessionUiStore.setState(uiBefore, true);
    }
  });

  test("delegates the assistant turn to the shared timeline bubble", () => {
    const appSource = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
    const sharedBubbleSource = readFileSync(
      new URL("../src/components/chat/ChatTimelineBubble.tsx", import.meta.url),
      "utf8",
    );
    const bubbleStart = appSource.indexOf("export function InteractiveChatTimelineBubble");
    const bubbleEnd = appSource.indexOf("function ChatBubble", bubbleStart);
    const bubbleSource = appSource.slice(bubbleStart, bubbleEnd);
    expect(sharedBubbleSource).toContain("export function ChatTimelineBubble(");
    expect(appSource).toContain(
      'import { ChatTimelineBubble, type ChatTimelineBubblePart } from "./components/chat/ChatTimelineBubble";',
    );
    expect(appSource).toContain("const MemoizedInteractiveChatTimelineBubble = memo(InteractiveChatTimelineBubble);");
    expect(appSource).toContain("const MemoizedChatComposerControlRow = memo(function ChatComposerControlRow");
    expect(appSource).toContain("const MemoizedChatComposerFooter = memo(function ChatComposerFooter");
    // Delegating to the shared bubble is the contract, not how the call is
    // formatted, so assert the element and its props separately.
    expect(bubbleSource).toContain("<ChatTimelineBubble");
    expect(bubbleSource).toContain("parts={presentationParts}");
    expect(bubbleSource).toContain("onExpandReasoning={openReasoningCenterStage}");

    // Ordering that survived the plan lifecycle it used to carry: the turn's
    // own content comes before its metrics and actions.
    const previousResponseIndex = bubbleSource.indexOf("data-chat-previous-response");
    const actionErrorIndex = bubbleSource.indexOf("{actionError &&");
    const metricsIndex = bubbleSource.indexOf("<ChatTurnMetrics message={message} />");

    expect(bubbleStart).toBeGreaterThanOrEqual(0);
    expect(bubbleEnd).toBeGreaterThan(bubbleStart);
    for (const markerIndex of [previousResponseIndex, actionErrorIndex, metricsIndex]) {
      expect(markerIndex).toBeGreaterThanOrEqual(0);
    }
    expect(actionErrorIndex).toBeGreaterThan(previousResponseIndex);
    expect(actionErrorIndex).toBeLessThan(metricsIndex);
    // The misleading whole-turn Restore control was deliberately removed.
    // Exact-turn Undo now lives on evidence-bound diff cards, never here.
    expect(bubbleSource).not.toContain("<TurnRestoreButton");
  });

  test("user images AND document/text attachment chips render above the message bubble", () => {
    const appSource = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
    const start = appSource.indexOf("export function InteractiveChatTimelineBubble(");
    const end = appSource.indexOf("const MemoizedInteractiveChatTimelineBubble", start);
    const source = appSource.slice(start, end);
    const article = source.indexOf('data-chat-message-id={message.id}');
    const imageAttachments = source.indexOf('<ChatAttachmentGallery attachments={message.attachments} />', article);
    const documentAttachments = source.indexOf('<SmartPasteTimelineCards attachments={message.attachments} />', article);
    const bubble = source.indexOf('"max-w-[min(936px,92%)] rounded-overlay px-4 py-3', article);
    expect(start).toBeGreaterThanOrEqual(0);
    expect(end).toBeGreaterThan(start);
    expect(article).toBeGreaterThanOrEqual(0);
    expect(imageAttachments).toBeGreaterThan(article);
    expect(documentAttachments).toBeGreaterThan(imageAttachments);
    expect(bubble).toBeGreaterThan(documentAttachments);
    // The old bug placed text/document cards after the user text inside the
    // bubble. There must now be one card mounting point, outside the bubble.
    expect(source.match(/<SmartPasteTimelineCards attachments=\{message\.attachments\}/g)).toHaveLength(1);
    const chipSource = readFileSync(new URL("../src/components/chat/SentTextAttachmentChips.tsx", import.meta.url), "utf8");
    expect(appSource).toContain("<SentTextAttachmentChips attachments={attachments} onPreview={setPreviewAttachment} />");
    expect(chipSource).toContain("self-end");
    expect(chipSource).toContain("max-w-[min(936px,92%)]");
    expect(chipSource).toContain("attachment) => !attachment.imageBase64");
    expect(chipSource).toContain("h-[136px] w-[136px]");
  });

  test("Smart Paste shows a human label instead of the internal native/context-menu source enum", () => {
    const appSource = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
    const modalSource = appSource.slice(appSource.indexOf("function SmartPasteModal("), appSource.indexOf("function ", appSource.indexOf("function SmartPasteModal(") + 10));
    expect(modalSource).toContain('data-smart-paste-source={modal.source}');
    expect(modalSource).toContain("chars · Pasted text");
    expect(modalSource).not.toContain("chars · {modal.source}");
  });
});

describe("workstation session entry points", () => {
  test("the session drawer and library can mount an existing session without replacing navigation", () => {
    const appSource = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
    const sessionCardSource = readFileSync(new URL("../src/components/ui/SessionCard.tsx", import.meta.url), "utf8");

    expect(appSource).toContain("await openSessionInWorkstation(sessionId);");
    expect(appSource).toContain("data-session-open-workstation");
    expect(appSource).toContain("onOpenWorkstation={() => void handleOpenWorkstation(session.sessionId)}");
    expect(sessionCardSource).toContain("data-session-open-workstation");
    expect(sessionCardSource).toContain("Open in Workstation");
  });

  test("the session library owns one trash hook so destructive actions refresh the visible trash list", () => {
    const appSource = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
    const start = appSource.indexOf("function SessionsView");
    const end = appSource.indexOf("function SessionFilterPill", start);
    const sessionsViewSource = appSource.slice(start, end);

    expect(sessionsViewSource.match(/useSessionTrash\(\)/g)?.length).toBe(1);
    expect(sessionsViewSource).toContain("trashedSessions,");
    expect(sessionsViewSource).toContain("refresh: refreshTrash,");
    expect(sessionsViewSource).toContain("emptyTrash,");
    expect(sessionsViewSource).toContain("setOpenError(describeError(error));");
  });
});

describe("project tree context-menu geometry", () => {
  test("opens an interior menu at the pointer with only the defined small gap", () => {
    const pointer = { x: 240, y: 180 };
    const coordinateSystem = { originX: 0, originY: 0, scaleX: 1, scaleY: 1 };
    const position = normalizeViewportCoordinates(pointer, coordinateSystem);

    expect(position).toEqual({ left: pointer.x + CONTEXT_MENU_GAP, top: pointer.y + CONTEXT_MENU_GAP });
    expect(position.left - pointer.x).toBeLessThanOrEqual(8);
    expect(position.top - pointer.y).toBeLessThanOrEqual(8);
  });

  test("keeps viewport pointer coordinates independent from project-tree scrolling", () => {
    const pointer = { x: 512, y: 288 };
    const position = normalizeViewportCoordinates(pointer, {
      originX: 0,
      originY: 0,
      scaleX: 1,
      scaleY: 1,
    });

    expect(position).toEqual({ left: pointer.x + CONTEXT_MENU_GAP, top: pointer.y + CONTEXT_MENU_GAP });

    const rendererSource = readFileSync(new URL("../src/components/contextMenu/ContextMenuRenderer.tsx", import.meta.url), "utf8");
    expect(rendererSource).toContain("normalizeViewportCoordinates({ x: menu.x, y: menu.y }");
    expect(rendererSource).not.toContain("scrollTop");
    expect(rendererSource).not.toContain("scrollLeft");
  });

  test("observes scaled or transformed portal space without lower-right drift or DPR conversion", () => {
    const portal = {
      clientWidth: 1000,
      clientHeight: 800,
      getBoundingClientRect: () => ({ left: 12, top: 18, width: 1250, height: 1200 }),
    };
    const coordinateSystem = getPortalCoordinateSystem(portal, null);
    const pointer = { x: 512, y: 420 };
    const position = normalizeViewportCoordinates(pointer, coordinateSystem);

    expect(coordinateSystem).toMatchObject({ originX: 12, originY: 18, scaleX: 1.25, scaleY: 1.5 });
    expect(coordinateSystem.originX + position.left * coordinateSystem.scaleX).toBeCloseTo(
      pointer.x + CONTEXT_MENU_GAP,
      6,
    );
    expect(coordinateSystem.originY + position.top * coordinateSystem.scaleY).toBeCloseTo(
      pointer.y + CONTEXT_MENU_GAP,
      6,
    );

    const geometrySource = readFileSync(new URL("../src/utils/contextMenuGeometry.ts", import.meta.url), "utf8");
    expect(geometrySource).toContain('computedNumber(root, "zoom")');
    expect(geometrySource).toContain("transformScale(root)");
    expect(geometrySource).not.toContain("devicePixelRatio");
  });

  test("clamps the full measured menu inside every visual viewport edge", () => {
    const viewport = getVisualViewportBounds(
      { width: 640, height: 360, offsetLeft: 20, offsetTop: 10 },
      { width: 1024, height: 768 },
    );
    const coordinateSystem = { originX: 0, originY: 0, scaleX: 1, scaleY: 1 };
    const menuSize = { width: 180, height: 120 };

    expect(viewport).toEqual({ left: 20, top: 10, width: 640, height: 360 });
    for (const pointer of [{ x: 0, y: 0 }, { x: 620, y: 340 }]) {
      const currentPosition = normalizeViewportCoordinates(pointer, coordinateSystem);
      const corrected = clampMeasuredMenuPosition({
        pointer,
        currentPosition,
        renderedMenu: { ...currentPosition, ...menuSize },
        viewport,
        coordinateSystem,
      });

      expect(corrected.left).toBeGreaterThanOrEqual(viewport.left);
      expect(corrected.top).toBeGreaterThanOrEqual(viewport.top);
      expect(corrected.left + menuSize.width).toBeLessThanOrEqual(viewport.left + viewport.width);
      expect(corrected.top + menuSize.height).toBeLessThanOrEqual(viewport.top + viewport.height);
    }
  });

  test("project tree uses shared file and folder menus with the correct session", () => {
    const appSource = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
    const geometrySource = readFileSync(new URL("../src/utils/contextMenuGeometry.ts", import.meta.url), "utf8");
    const rendererSource = readFileSync(new URL("../src/components/contextMenu/ContextMenuRenderer.tsx", import.meta.url), "utf8");
    const providerSource = readFileSync(new URL("../src/components/contextMenu/ContextMenuProvider.tsx", import.meta.url), "utf8");
    expect(appSource).toContain('data-context-session-id={surfaceSessionId ?? undefined}');
    expect(appSource).toContain('data-code-mode-folder={node.path}');
    expect(appSource).toContain('data-code-mode-file={node.path}');
    expect(appSource).not.toContain('function TreeRowContextMenu');
    expect(appSource).not.toContain('setTreeContextMenu(');
    expect(providerSource).toContain('document.addEventListener("contextmenu", onContextMenu, true)');
    expect(rendererSource).toContain('getPortalCoordinateSystem(document.body, document.documentElement)');
    expect(rendererSource).toContain('getVisualViewportBounds(window.visualViewport ?? null');
    expect(rendererSource).toContain('element.getBoundingClientRect()');
    expect(rendererSource).toContain('clampMeasuredMenuPosition({');
    expect(rendererSource).not.toContain('devicePixelRatio');
    expect(geometrySource).not.toContain("devicePixelRatio");
  });
});
