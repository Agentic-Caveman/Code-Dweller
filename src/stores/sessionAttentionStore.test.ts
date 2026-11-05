import { describe, expect, test } from "bun:test";
import type { OwnedEventEnvelope } from "../lib/sessionIdentity";
import {
  initialSessionAttentionState,
  routeAttention,
  useSessionAttentionStore,
  type AttentionRecord,
} from "./sessionAttentionStore";

const attention = (sessionId: string, attentionId: string): AttentionRecord => ({
  attentionId,
  owner: { sessionId },
  kind: "workCompleted",
  title: "Work completed",
  bodyPreview: "done",
  targetPanel: "agents",
  createdAt: "2026-08-09T00:00:00Z",
  readAt: null,
  resolvedAt: null,
});

const envelope = (record: AttentionRecord): OwnedEventEnvelope<AttentionRecord> => ({
  messageId: record.attentionId,
  correlationId: record.attentionId,
  causationId: record.owner.runId,
  owner: record.owner,
  occurredAt: record.createdAt,
  payload: record,
});

describe("session attention store", () => {
  test("stores a hidden session record without changing the visible session", () => {
    useSessionAttentionStore.setState(initialSessionAttentionState());
    useSessionAttentionStore.getState().setDisplayedSessionId("session-b");
    useSessionAttentionStore.getState().applyEnvelope(envelope(attention("session-a", "attention-a")));

    const state = useSessionAttentionStore.getState();
    expect(state.displayedSessionId).toBe("session-b");
    expect(state.recordsBySession["session-a"]).toHaveLength(1);
    expect(state.recordsBySession["session-b"]).toBeUndefined();
  });

  test("deduplicates replayed attention IDs within the owner session", () => {
    useSessionAttentionStore.setState(initialSessionAttentionState());
    const record = attention("session-a", "attention-a");
    useSessionAttentionStore.getState().applyEnvelope(envelope(record));
    useSessionAttentionStore.getState().applyEnvelope(envelope(record));

    expect(useSessionAttentionStore.getState().recordsBySession["session-a"]).toHaveLength(1);
  });

  test("routes by owner focus and app focus, never by displayed session", () => {
    const record = attention("session-a", "attention-a");
    expect(routeAttention(record, { displayedSessionId: "session-a", ownerFocused: true, appFocused: true })).toBe("inline");
    expect(routeAttention(record, { displayedSessionId: "session-b", ownerFocused: false, appFocused: true })).toBe("toast");
    expect(routeAttention(record, { displayedSessionId: "session-b", ownerFocused: false, appFocused: false })).toBe("os");
  });

  test("reading one owner does not clear another owner", () => {
    useSessionAttentionStore.setState(initialSessionAttentionState());
    useSessionAttentionStore.getState().applyEnvelope(envelope(attention("session-a", "attention-a")));
    useSessionAttentionStore.getState().applyEnvelope(envelope(attention("session-b", "attention-b")));
    useSessionAttentionStore.getState().markRead("session-a", "attention-a");

    expect(useSessionAttentionStore.getState().unreadForSession("session-a")).toHaveLength(0);
    expect(useSessionAttentionStore.getState().unreadForSession("session-b")).toHaveLength(1);
  });

  test("a later owner update resolves an existing attention record", () => {
    const record = attention("session-a", "permission-a");
    useSessionAttentionStore.getState().applyEnvelope(envelope(record));
    useSessionAttentionStore.getState().applyEnvelope(
      envelope({ ...record, resolvedAt: "2026-08-09T00:01:00Z" }),
    );
    expect(useSessionAttentionStore.getState().unreadForSession("session-a")).toHaveLength(0);
  });
});
