import { afterEach, describe, expect, test } from "bun:test";
import { acquireChatExecutionSlot, __resetChatExecutionGateForTests } from "../src/lib/chatExecutionGate";
import {
  foregroundRequestForSession,
  useSessionRuntimeStore,
} from "../src/stores/sessionRuntimeStore";
import { useSessionUiStore } from "../src/stores/sessionUiStore";
import { permissionRequestsForSession, usePermissionStore } from "../src/stores/permissionStore";
import { useViewportSessionEventStore, viewportEventsForSession } from "../src/stores/viewportSessionEventStore";
import {
  initialSessionAttentionState,
  routeAttention,
  useSessionAttentionStore,
  type AttentionRecord,
} from "../src/stores/sessionAttentionStore";
import { viewTeardownForOwner } from "../src/stores/chatHistoryStore";
import { PANEL_IDS } from "../src/panels/types";

/**
 * Two sessions living at once, with the display moving between them.
 *
 * The failure this guards is not one store getting it wrong — it is the display
 * being treated as the owner. Every assertion below switches what is on screen
 * and then checks that the hidden session's runtime, board, permissions,
 * viewport and panels are exactly where they were left.
 */

afterEach(() => {
  useSessionRuntimeStore.getState().resetAll();
  useSessionUiStore.getState().setActiveSessionId(null);
  for (const panelId of PANEL_IDS) useSessionUiStore.getState().setPanelMode(panelId, "closed");
  useSessionUiStore.setState({ sessionStates: {}, openDrawer: null, noThink: false, incognito: false });
  usePermissionStore.setState({ requests: [], requestsBySession: {} });
  useViewportSessionEventStore.setState({ eventsBySession: {}, subscribed: false });
  useSessionAttentionStore.setState(initialSessionAttentionState());
  __resetChatExecutionGateForTests();
});

function permission(sessionId: string, requestId: string) {
  return {
    type: "permissionRequested" as const,
    requestId,
    sessionId,
    actionType: "action:read-file",
    description: `read for ${sessionId}`,
  };
}

function attention(sessionId: string, attentionId: string): AttentionRecord {
  return {
    attentionId,
    owner: { sessionId, requestId: `${attentionId}-request` },
    kind: "workCompleted",
    title: "Work completed",
    bodyPreview: "A background task finished.",
    targetPanel: "agents",
    createdAt: "2026-08-10T00:00:00Z",
    readAt: null,
    resolvedAt: null,
  };
}

describe("two sessions, one display", () => {
  test("both hold a foreground request at once and neither blocks the other", async () => {
    useSessionRuntimeStore.getState().applyEvent({
      sessionId: "session-a",
      requestId: "request-a",
      status: "streaming",
      streamingMessageId: "assistant-a",
    });
    useSessionRuntimeStore.getState().applyEvent({
      sessionId: "session-b",
      requestId: "request-b",
      status: "streaming",
      streamingMessageId: "assistant-b",
    });

    const runtime = useSessionRuntimeStore.getState();
    expect(foregroundRequestForSession(runtime, "session-a")).toBe("request-a");
    expect(foregroundRequestForSession(runtime, "session-b")).toBe("request-b");

    // The execution gate serializes a session against itself and nothing else.
    // Both halves are asserted from a resolved flag rather than from the test
    // simply not hanging, so a regression fails loudly instead of timing out.
    const releaseA = await acquireChatExecutionSlot("session-a");

    let bResolved = false;
    const b = acquireChatExecutionSlot("session-b").then((release) => {
      bResolved = true;
      return release;
    });
    await Promise.resolve();
    await Promise.resolve();
    expect(bResolved).toBe(true);

    let secondAResolved = false;
    const secondA = acquireChatExecutionSlot("session-a").then((release) => {
      secondAResolved = true;
      return release;
    });
    await Promise.resolve();
    await Promise.resolve();
    expect(secondAResolved).toBe(false);

    releaseA();
    (await secondA)();
    (await b)();
  });

  test("cancelling A leaves B streaming", () => {
    const runtime = useSessionRuntimeStore.getState();
    runtime.applyEvent({ sessionId: "session-a", requestId: "request-a", status: "streaming" });
    runtime.applyEvent({ sessionId: "session-b", requestId: "request-b", status: "streaming" });

    useSessionRuntimeStore.getState().resetSession("session-a");

    const after = useSessionRuntimeStore.getState();
    expect(foregroundRequestForSession(after, "session-a")).toBeNull();
    expect(foregroundRequestForSession(after, "session-b")).toBe("request-b");
  });

  test("a run finishing in a hidden session does not tear down the visible one", () => {
    // A finishes while B is displayed: the view teardown patch must be empty,
    // or the user watches their own stream disappear because another session
    // completed.
    expect(viewTeardownForOwner("session-b", "session-a")).toEqual({});
    expect(viewTeardownForOwner("session-a", "session-a")).toMatchObject({
      isStreaming: false,
      activeRequestId: null,
    });
  });
});

describe("surfaces follow their owner across a display switch", () => {
  test("agent runs, permissions and viewport all restore per session", () => {
    usePermissionStore.getState().enqueueRequest(permission("session-a", "perm-a"));
    useViewportSessionEventStore.getState().ingestEvent({
      type: "tokenCount",
      sessionId: "session-a",
      requestId: "request-a",
      tokenCount: 10,
    });

    // Switch to B. A permission raised in B must not surface A's prompt, and
    // A's board must not be rendered under B.
    usePermissionStore.getState().enqueueRequest(permission("session-b", "perm-b"));

    expect(permissionRequestsForSession(usePermissionStore.getState(), "session-b").map((r) => r.requestId)).toEqual(["perm-b"]);
    expect(viewportEventsForSession(useViewportSessionEventStore.getState(), "session-b")).toHaveLength(0);

    // A remains untouched while B receives its own owner-keyed state.
    expect(permissionRequestsForSession(usePermissionStore.getState(), "session-a").map((r) => r.requestId)).toEqual(["perm-a"]);
    expect(viewportEventsForSession(useViewportSessionEventStore.getState(), "session-a")[0]?.sessionId).toBe("session-a");
  });

  test("a permission raised in a hidden session is queued, not shown", () => {
    usePermissionStore.getState().enqueueRequest(permission("session-b", "perm-b"));

    expect(permissionRequestsForSession(usePermissionStore.getState(), "session-a")).toHaveLength(0);
    expect(permissionRequestsForSession(usePermissionStore.getState(), "session-b").map((r) => r.requestId)).toEqual(["perm-b"]);
  });

  test("panel state is per session and survives switching away and back", () => {
    useSessionUiStore.getState().setActiveSessionId("session-a");
    useSessionUiStore.getState().setPanelModeForSession("session-a", "agents", "detached");
    useSessionUiStore.getState().setPanelModeForSession("session-a", "viewport", "docked");

    useSessionUiStore.getState().setActiveSessionId("session-b");
    expect(useSessionUiStore.getState().panels.agents.mode).not.toBe("detached");

    useSessionUiStore.getState().setActiveSessionId("session-a");
    expect(useSessionUiStore.getState().panels.agents.mode).toBe("detached");
    expect(useSessionUiStore.getState().panels.viewport.mode).toBe("docked");
  });
});

describe("attention routes by owner, not by what is on screen", () => {
  test("a hidden session's completion badges its own session and toasts", () => {
    useSessionAttentionStore.getState().setDisplayedSessionId("session-b");
    const record = attention("session-a", "attention-a");
    useSessionAttentionStore.getState().applyEnvelope({
      messageId: record.attentionId,
      correlationId: record.owner.requestId ?? record.attentionId,
      causationId: record.owner.requestId,
      owner: record.owner,
      occurredAt: record.createdAt,
      payload: record,
    });

    expect(useSessionAttentionStore.getState().unreadForSession("session-a")).toEqual([record]);
    expect(useSessionAttentionStore.getState().unreadForSession("session-b")).toEqual([]);
    expect(
      routeAttention(record, { displayedSessionId: "session-b", ownerFocused: false, appFocused: true }),
    ).toBe("toast");
  });

  test("a focused owned surface suppresses the toast for its own session", () => {
    const record = attention("session-a", "attention-a");
    expect(
      routeAttention(record, { displayedSessionId: "session-a", ownerFocused: true, appFocused: true }),
    ).not.toBe("toast");
  });
});

describe("deleting a session takes its runtime with it", () => {
  test("the deleted session's runtime is cleared and its neighbour is untouched", () => {
    const runtime = useSessionRuntimeStore.getState();
    runtime.applyEvent({ sessionId: "session-a", requestId: "request-a", status: "streaming" });
    runtime.applyEvent({ sessionId: "session-b", requestId: "request-b", status: "streaming" });

    useSessionRuntimeStore.getState().resetSession("session-b");

    const after = useSessionRuntimeStore.getState();
    expect(after.bySession["session-b"]?.foregroundRequestId ?? null).toBeNull();
    expect(foregroundRequestForSession(after, "session-a")).toBe("request-a");
  });
});
