// ---------------------------------------------------------------------------
// assistantRenderSegments — request identity vs. render-segment identity.
//
// One inference request may legitimately own several Assistant RENDER
// segments. When durable visible input becomes provider-visible mid-request
// (a Normal-priority Human correction at its strict PostToolBatch boundary, or
// a visible lower-authority Agent message at the generic pass boundary), the
// backend rolls the request's render identity (`hostMessageId`) to a fresh
// segment id and emits
// `assistantRenderSegmentRollover` carrying:
//
//   requestId        — the UNCHANGED inference request identity
//   hostMessageId    — the Assistant bubble that owned the request until now
//   segmentId        — the new Assistant bubble for everything after the steer
//   steerMessageIds  — transcript bubbles of the visible injected items that
//                      caused the roll (new segment renders after the last)
//
// The renderer's job is purely to reflect the backend's chronology: finalize
// the prior segment's visible content, insert the new segment after the Human
// bubble, and rebind the live stream/tool correlation. This module is the
// single, provenance-free correlation layer; it deliberately knows nothing
// about workspace sessions, chat history, or inference lanes.
//
// The registry exists so the chat surface can register an exact-request
// listener (only the request that owns the run rebinds its own sink) while
// the execution-event ingestion path dispatches to every registered listener
// without importing the chat store.
// ---------------------------------------------------------------------------

import type { ExecutionEvent } from "../ipc/executionStream";
import type { ChatTimelineMessage } from "../stores/chatHistoryStore";

export const ASSISTANT_RENDER_SEGMENT_ROLLOVER_EVENT = "assistantRenderSegmentRollover";

export interface AssistantRenderSegmentRoll {
  requestId: string;
  sessionId?: string;
  /** Render identity that owned the request until the steer boundary. */
  hostMessageId: string;
  /** New render identity for everything that follows the Human steer. */
  segmentId: string;
  /** Transcript message ids of visible injected Human/Agent items that caused the roll. */
  steerMessageIds: string[];
}

export type AssistantRenderSegmentRollListener = (roll: AssistantRenderSegmentRoll) => void;

const listenersByRequest = new Map<string, Set<AssistantRenderSegmentRollListener>>();

/** Register an exact-request listener. Returns an unsubscribe function. */
export function listenForAssistantRenderSegmentRoll(
  requestId: string,
  listener: AssistantRenderSegmentRollListener,
): () => void {
  let listeners = listenersByRequest.get(requestId);
  if (!listeners) {
    listeners = new Set();
    listenersByRequest.set(requestId, listeners);
  }
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
    if (listeners.size === 0) listenersByRequest.delete(requestId);
  };
}

/** Dispatch an exact-request roll to every registered listener (no-op when none). */
export function dispatchAssistantRenderSegmentRoll(roll: AssistantRenderSegmentRoll): void {
  const listeners = listenersByRequest.get(roll.requestId);
  if (!listeners || listeners.size === 0) return;
  for (const listener of [...listeners]) {
    try {
      listener(roll);
    } catch (error) {
      console.error("[assistantRenderSegments] roll listener failed:", error);
    }
  }
}

function str(value: unknown): string | undefined {
  return typeof value === "string" && value.length > 0 ? value : undefined;
}

/**
 * Decode an `assistantRenderSegmentRollover` execution event into a roll and
 * dispatch it. Returns true when the event was recognized and dispatched.
 * Any other event type is not ours and is left untouched.
 */
export function routeAssistantRenderSegmentRollover(event: ExecutionEvent): boolean {
  const eventType = str(event.type) ?? str(event.eventType) ?? str(event.event_type);
  if (eventType !== ASSISTANT_RENDER_SEGMENT_ROLLOVER_EVENT) return false;
  const requestId = str(event.requestId) ?? str(event.request_id);
  const hostMessageId = str(event.hostMessageId) ?? str(event.host_message_id);
  const segmentId = str(event.segmentId) ?? str(event.segment_id);
  if (!requestId || !hostMessageId || !segmentId) return false;
  const rawSteerIds = Array.isArray(event.steerMessageIds) ? event.steerMessageIds : [];
  const steerMessageIds = rawSteerIds
    .map((value) => (typeof value === "string" ? value : ""))
    .filter((value) => value.length > 0);
  dispatchAssistantRenderSegmentRoll({
    requestId,
    sessionId: str(event.sessionId) ?? str(event.session_id),
    hostMessageId,
    segmentId,
    steerMessageIds,
  });
  return true;
}

/** Pure insertion point resolver: given the current transcript and the visible
 *  input bubbles that caused the roll, return the insertion index of the new
 *  Assistant segment. The segment renders AFTER the last present input bubble.
 *  When none of the
 *  steer bubbles is present in the transcript, the segment appends at the
 *  tail — the only order that can never strand its content. */
export function rolledSegmentInsertIndex(
  messages: ChatTimelineMessage[],
  steerMessageIds: string[],
): number {
  let lastIndex = -1;
  for (const messageId of steerMessageIds) {
    const index = messages.findIndex((message) => message.id === messageId);
    if (index > lastIndex) lastIndex = index;
  }
  return lastIndex < 0 ? messages.length : lastIndex + 1;
}
