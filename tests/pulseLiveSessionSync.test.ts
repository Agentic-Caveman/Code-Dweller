import { afterEach, beforeEach, describe, expect, test } from "bun:test";
import {
  chatHistoryStoreForSessionId,
  mergeReconciledSessionMessages,
  resetChatHistoryRegistryForTests,
  type ChatTimelineMessage,
} from "../src/stores/chatHistoryStore";
import {
  finishedPulseSessionId,
  handlePulseExecutionEvent,
  usePulseStore,
} from "../src/stores/pulseStore";

const originalLoadSnapshot = usePulseStore.getState().loadSnapshot;
const flush = async () => { await Promise.resolve(); await Promise.resolve(); await Promise.resolve(); };
const msg = (id: string, role: "user" | "assistant", content: string, status: "ready" | "streaming" = "ready"):
  ChatTimelineMessage => ({ id, role, content, status, createdAt: 1 });

beforeEach(() => {
  resetChatHistoryRegistryForTests();
  // A Pulse terminal event also requests a Workshop snapshot refresh; keep
  // these tests on the chat reconciliation path without invoking Tauri IPC.
  usePulseStore.setState({ loadSnapshot: async () => {} });
});

afterEach(() => {
  resetChatHistoryRegistryForTests();
  usePulseStore.setState({ loadSnapshot: originalLoadSnapshot });
});

describe("Pulse terminal notification restores the mounted chat immediately", () => {
  test("uses flattened Rust execution event sessionId, not absent payload.sessionId", async () => {
    const owner = chatHistoryStoreForSessionId("pulse-owner-flat");
    let reconciles = 0;
    owner.setState({
      sessionId: "pulse-owner-flat",
      reconcileSession: async (session) => { expect(session).toBe("pulse-owner-flat"); reconciles++; },
      loadSessionById: async () => { throw new Error("full reload would discard streaming state"); },
    });
    const event = { type: "pulseRunCompleted", sessionId: "pulse-owner-flat", runId: "pulse-run-1" };
    expect(finishedPulseSessionId(event)).toBe("pulse-owner-flat");
    handlePulseExecutionEvent(event);
    await flush();
    expect(reconciles).toBe(1);
    expect(finishedPulseSessionId({ type: "pulseRunFailed", sessionId: "pulse-owner-flat" })).toBe("pulse-owner-flat");
    expect(finishedPulseSessionId({ type: "pulseRunFailed", payload: { sessionId: "pulse-owner-flat" } })).toBeNull();
    expect(finishedPulseSessionId({ type: "pulseTickStarted", sessionId: "pulse-owner-flat" })).toBeNull();
  });

  test("refreshes failure evidence without stopping an unrelated active chat stream", async () => {
    const owner = chatHistoryStoreForSessionId("pulse-owner-streaming");
    const live = msg("assistant-live", "assistant", "still receiving tokens", "streaming");
    const existing = [msg("user-live", "user", "unrelated task"), live];
    let reconciles = 0;
    owner.setState({
      sessionId: "pulse-owner-streaming",
      isStreaming: true,
      activeRequestId: "chat-live-request",
      activeAssistantMessageId: "assistant-live",
      messages: existing,
      reconcileSession: async () => { reconciles++; },
    });
    handlePulseExecutionEvent({ type: "pulseRunFailed", sessionId: "pulse-owner-streaming", httpStatus: 402 });
    await flush();
    expect(reconciles).toBe(1);
    expect(owner.getState().isStreaming).toBe(true);
    expect(owner.getState().activeRequestId).toBe("chat-live-request");
    expect(owner.getState().messages).toEqual(existing);
  });

  test("coalesced completions are replayed after the first in-flight reconcile", async () => {
    const owner = chatHistoryStoreForSessionId("pulse-owner-coalesce");
    let finishFirst: (() => void) | undefined;
    const first = new Promise<void>((resolve) => { finishFirst = resolve; });
    let reads = 0;
    owner.setState({
      sessionId: "pulse-owner-coalesce",
      reconcileSession: async () => { reads++; if (reads === 1) await first; },
    });
    handlePulseExecutionEvent({ type: "pulseRunCompleted", sessionId: "pulse-owner-coalesce" });
    handlePulseExecutionEvent({ type: "pulseRunFailed", sessionId: "pulse-owner-coalesce" });
    expect(reads).toBe(1);
    finishFirst?.();
    await flush();
    expect(reads).toBe(2);
  });

  test("an event during initial session load is reconciled after that store is hydrated", async () => {
    const owner = chatHistoryStoreForSessionId("pulse-owner-hydrating");
    let reads = 0;
    owner.setState({ reconcileSession: async () => { reads++; } });
    handlePulseExecutionEvent({ type: "pulseRunCompleted", sessionId: "pulse-owner-hydrating" });
    expect(reads).toBe(0);
    owner.setState({ sessionId: "pulse-owner-hydrating" });
    await flush();
    expect(reads).toBe(1);
  });
});

describe("non-destructive durable session reconciliation", () => {
  test("inserts a Pulse answer before a newer user turn and preserves live streaming state", () => {
    const held = [msg("old", "user", "earlier"), msg("new-user", "user", "newer"),
      msg("stream", "assistant", "live partial text", "streaming")];
    const disk = [msg("old", "user", "earlier"), msg("pulse-result", "assistant", "completed Pulse result"),
      msg("new-user", "user", "newer")];
    const merged = mergeReconciledSessionMessages(held, disk, new Set(["stream"]));
    expect(merged.map((message) => message.id)).toEqual(["old", "pulse-result", "new-user", "stream"]);
    expect(merged[3]).toBe(held[2]);
  });

  test("keeps exact active same-id stream and adopts committed answer after stream retires", () => {
    const live = msg("same", "assistant", "actual live tokens", "streaming");
    const disk = msg("same", "assistant", "completed disk answer");
    expect(mergeReconciledSessionMessages([live], [disk], new Set(["same"]))[0]).toBe(live);
    const stopped = { ...live, content: "" , status: "ready" as const };
    expect(mergeReconciledSessionMessages([stopped], [disk])[0].content).toBe("completed disk answer");
  });

  test("never demotes a backend host diagnostic into an ordinary user bubble", () => {
    const held = [{ ...msg("host-failure", "user", ""), recordKind: undefined }];
    const disk = [{ ...msg("host-failure", "user", "Pulse failed: HTTP 402"),
      recordKind: "hostRecoveredEvidence" as const, status: "error" as const }];
    const merged = mergeReconciledSessionMessages(held, disk);
    expect(merged[0].recordKind).toBe("hostRecoveredEvidence");
    expect(merged[0].content).toContain("HTTP 402");
  });
});
