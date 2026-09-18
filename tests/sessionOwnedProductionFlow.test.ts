import { afterEach, describe, expect, test } from "bun:test";
import type { OwnedEventEnvelope } from "../src/lib/sessionIdentity";
import { acquireChatExecutionSlot, __resetChatExecutionGateForTests } from "../src/lib/chatExecutionGate";
import { updateAssistantMessageForSession, viewTeardownForOwner, createChatHistoryStore, type ChatTimelineMessage } from "../src/stores/chatHistoryStore";
import { initialSessionAttentionState, routeAttention, useSessionAttentionStore, type AttentionRecord } from "../src/stores/sessionAttentionStore";
import { useSessionRuntimeStore } from "../src/stores/sessionRuntimeStore";
import { useSessionUiStore } from "../src/stores/sessionUiStore";
import { useViewportSessionEventStore, viewportEventsForSession } from "../src/stores/viewportSessionEventStore";
import { PANEL_IDS } from "../src/panels/types";

afterEach(() => {
  // These are singleton UI projections in the desktop, so this integration
  // fixture must leave them exactly as a fresh app would find them. Otherwise
  // a later store test can legitimately restore the fixture's session state.
  useSessionUiStore.getState().setActiveSessionId(null);
  for (const panelId of PANEL_IDS) useSessionUiStore.getState().setPanelMode(panelId, "closed");
  useSessionUiStore.getState().setPlanDagOpen(false);
  useSessionUiStore.setState({ sessionStates: {}, openDrawer: null, noThink: false, incognito: false });
  useViewportSessionEventStore.setState({ eventsBySession: {}, subscribed: false });
  useSessionRuntimeStore.getState().resetAll();
  useSessionAttentionStore.setState(initialSessionAttentionState());
  __resetChatExecutionGateForTests();
});

function message(id: string, content: string): ChatTimelineMessage {
  return { id, role: "assistant", content, status: "complete" };
}

function attention(sessionId: string, attentionId: string): AttentionRecord {
  return {
    attentionId,
    owner: { sessionId, requestId: `${attentionId}-request` },
    kind: "workCompleted",
    title: "Work completed",
    bodyPreview: "A background task completed.",
    targetPanel: "agents",
    createdAt: "2026-08-09T00:00:00Z",
    readAt: null,
    resolvedAt: null,
  };
}

function envelope(record: AttentionRecord): OwnedEventEnvelope<AttentionRecord> {
  return {
    messageId: record.attentionId,
    correlationId: record.owner.requestId ?? record.attentionId,
    causationId: record.owner.requestId,
    owner: record.owner,
    occurredAt: record.createdAt,
    payload: record,
  };
}

describe("session-owned production flow", () => {
  test("A and B retain independent roots, modes, messages, and hidden stream updates", () => {
    const sessionA = createChatHistoryStore();
    const sessionB = createChatHistoryStore();
    const assistantA = message("assistant-a", "A");
    const assistantB = message("assistant-b", "B");

    sessionA.setState({ sessionId: "session-a", workspaceRoot: "C:/repo-a", interactionMode: "code", messages: [assistantA], detachedMessages: {} });
    sessionB.setState({ sessionId: "session-b", workspaceRoot: "C:/repo-b", interactionMode: "caveman", messages: [assistantB], detachedMessages: {} });
    const hiddenPatch = updateAssistantMessageForSession(
      { sessionId: "session-b", messages: [assistantB], detachedMessages: { "session-a": [assistantA] } },
      "session-a",
      "assistant-a",
      (current) => ({ ...current, content: "A finished while hidden" }),
    );

    expect(sessionA.getState().workspaceRoot).toBe("C:/repo-a");
    expect(sessionB.getState().workspaceRoot).toBe("C:/repo-b");
    expect(sessionA.getState().interactionMode).toBe("code");
    expect(sessionB.getState().interactionMode).toBe("caveman");
    expect(hiddenPatch.messages).toEqual([assistantB]);
    expect(hiddenPatch.detachedMessages?.["session-a"]?.[0].content).toBe("A finished while hidden");
    expect(viewTeardownForOwner("session-b", "session-a")).toEqual({});
    expect(viewTeardownForOwner("session-a", "session-a")).toMatchObject({ isStreaming: false, activeRequestId: null });
  });

  test("panel, agent runs, sub-agent, viewport, and runtime projections switch without cross-session rendering", () => {
    useSessionUiStore.getState().setActiveSessionId("session-a");
    useSessionUiStore.getState().setPanelModeForSession("session-a", "agents", "docked");
    useSessionUiStore.getState().setPlanDagOpenForSession("session-a", false);
    useViewportSessionEventStore.getState().ingestEvent({ type: "tokenCount", sessionId: "session-a", requestId: "request-a", tokenCount: 10 });
    useSessionRuntimeStore.getState().resetAll();
    useSessionRuntimeStore.getState().applyEvent({ sessionId: "session-a", requestId: "request-a", status: "streaming", streamingMessageId: "assistant-a" });

    useSessionUiStore.getState().setActiveSessionId("session-b");
    useSessionUiStore.getState().setPanelModeForSession("session-b", "viewport", "docked");
    useSessionUiStore.getState().setPlanDagOpenForSession("session-b", true);
    useViewportSessionEventStore.getState().ingestEvent({ type: "tokenCount", sessionId: "session-b", requestId: "request-b", tokenCount: 20 });
    useSessionRuntimeStore.getState().applyEvent({ sessionId: "session-b", requestId: "request-b", status: "streaming", streamingMessageId: "assistant-b" });

    expect(useSessionUiStore.getState().panels.viewport.mode).toBe("docked");
    expect(useSessionUiStore.getState().planDagOpen).toBe(true);
    expect(viewportEventsForSession(useViewportSessionEventStore.getState(), "session-b")[0]?.sessionId).toBe("session-b");
    expect(useSessionRuntimeStore.getState().bySession["session-a"]?.foregroundRequestId).toBe("request-a");

    useSessionUiStore.getState().setActiveSessionId("session-a");
    expect(useSessionUiStore.getState().panels.agents.mode).toBe("docked");
    expect(useSessionUiStore.getState().planDagOpen).toBe(false);
    expect(viewportEventsForSession(useViewportSessionEventStore.getState(), "session-a")[0]?.sessionId).toBe("session-a");
  });

  test("hidden owner attention routes to the toast while the visible session remains unread independently", () => {
    useSessionAttentionStore.setState(initialSessionAttentionState());
    useSessionAttentionStore.getState().setDisplayedSessionId("session-b");
    const record = attention("session-a", "attention-a");
    useSessionAttentionStore.getState().applyEnvelope(envelope(record));

    expect(useSessionAttentionStore.getState().unreadForSession("session-a")).toEqual([record]);
    expect(useSessionAttentionStore.getState().unreadForSession("session-b")).toEqual([]);
    expect(routeAttention(record, { displayedSessionId: "session-b", ownerFocused: false, appFocused: true })).toBe("toast");
  });

  test("different sessions can execute concurrently while one session remains serialized", async () => {
    __resetChatExecutionGateForTests();
    const releaseA = await acquireChatExecutionSlot("session-a");
    const releaseB = await acquireChatExecutionSlot("session-b");
    releaseB();
    releaseA();

    const firstA = await acquireChatExecutionSlot("session-a");
    let secondAResolved = false;
    const secondA = acquireChatExecutionSlot("session-a").then((release) => {
      secondAResolved = true;
      return release;
    });
    await Promise.resolve();
    expect(secondAResolved).toBe(false);
    firstA();
    const releaseSecondA = await secondA;
    releaseSecondA();
    __resetChatExecutionGateForTests();
  });
});
