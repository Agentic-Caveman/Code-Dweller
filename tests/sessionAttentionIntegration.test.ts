import { describe, expect, test } from "bun:test";
import type { OwnedEventEnvelope } from "../src/lib/sessionIdentity";
import {
  initialSessionAttentionState,
  routeAttention,
  useSessionAttentionStore,
  type AttentionRecord,
} from "../src/stores/sessionAttentionStore";

function backgroundCompletion(sessionId: string, requestId: string, attentionId: string): AttentionRecord {
  return {
    attentionId,
    owner: { sessionId, requestId },
    kind: "workCompleted",
    title: "Background command completed",
    bodyPreview: "A background command completed. Use read_command_job for its retained output.",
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

describe("background completion attention routing", () => {
  test("completion for hidden session A never appears in visible session B", () => {
    useSessionAttentionStore.setState(initialSessionAttentionState());
    useSessionAttentionStore.getState().setDisplayedSessionId("session-b");
    const record = backgroundCompletion("session-a", "request-a", "background-job-a");

    useSessionAttentionStore.getState().applyEnvelope(envelope(record));

    expect(useSessionAttentionStore.getState().unreadForSession("session-a")).toEqual([record]);
    expect(useSessionAttentionStore.getState().unreadForSession("session-b")).toEqual([]);
    expect(routeAttention(record, {
      displayedSessionId: "session-b",
      ownerFocused: false,
      appFocused: true,
    })).toBe("toast");
  });

  test("replayed terminal completion is exactly once and reading A preserves B", () => {
    useSessionAttentionStore.setState(initialSessionAttentionState());
    const recordA = backgroundCompletion("session-a", "request-a", "background-job-a");
    const recordB = backgroundCompletion("session-b", "request-b", "background-job-b");

    useSessionAttentionStore.getState().applyEnvelope(envelope(recordA));
    useSessionAttentionStore.getState().applyEnvelope(envelope(recordA));
    useSessionAttentionStore.getState().applyEnvelope(envelope(recordB));
    useSessionAttentionStore.getState().markRead("session-a", recordA.attentionId);

    expect(useSessionAttentionStore.getState().unreadForSession("session-a")).toEqual([]);
    expect(useSessionAttentionStore.getState().unreadForSession("session-b")).toEqual([recordB]);
    expect(useSessionAttentionStore.getState().recordsBySession["session-a"]).toHaveLength(1);
  });
});
