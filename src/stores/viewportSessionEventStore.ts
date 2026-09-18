import { create } from "zustand";
import { listenExecutionEvents, type ExecutionEvent } from "../ipc/executionStream";
import { eventTab, type ViewportTabId } from "../lib/viewportEventRouting";

export const RING_BUFFER_CAP = 500;

export interface SessionViewportEvent {
  event: ExecutionEvent;
  sessionId: string | null;
  tab: ViewportTabId;
  timestamp: number;
  type: string;
  requestId: string | null;
  hostMessageId: string | null;
}

interface ViewportSessionEventStore {
  /** Every session's viewport events. Read one with `viewportEventsForSession`. */
  /** Drop everything held for a session the backend no longer has. */
  forgetSession: (sessionId: string) => void;
  eventsBySession: Record<string, SessionViewportEvent[]>;
  subscribed: boolean;
  ensureSubscribed: () => void;
  /** Test / direct ingest path — same retention rules as the live listener. */
  ingestEvent: (event: ExecutionEvent, timestamp?: number) => void;
  clearSessionEvents: (sessionId: string | null) => void;
  sessionEventsForTab: (sessionId: string | null, tabId: ViewportTabId) => SessionViewportEvent[];
  sessionStatusEvents: (sessionId: string | null) => SessionViewportEvent[];
}

function stringField(event: ExecutionEvent, ...keys: string[]): string | null {
  for (const key of keys) {
    const value = event[key];
    if (typeof value === "string" && value.length > 0) return value;
  }
  return null;
}

function sessionKey(sessionId: string | null): string {
  return sessionId?.trim() || "\u0000unscoped";
}

export function normalizeEvent(
  event: ExecutionEvent,
  timestamp: number = Date.now(),
): SessionViewportEvent {
  return {
    event,
    sessionId: stringField(event, "sessionId", "session_id"),
    tab: eventTab(event),
    timestamp,
    type: String(event.type ?? ""),
    requestId: stringField(event, "requestId", "request_id"),
    hostMessageId: stringField(event, "hostMessageId", "host_message_id"),
  };
}

/**
 * Most-specific available request/session identity for superseding tokenCount
 * snapshots. Prefer requestId, then hostMessageId, else a single
 * session-wide bucket (null ids).
 */
export function tokenCountIdentityKey(entry: {
  requestId: string | null;
  hostMessageId: string | null;
}): string {
  if (entry.requestId) return `request:${entry.requestId}`;
  if (entry.hostMessageId) return `hostMessage:${entry.hostMessageId}`;
  return "session";
}

function isTokenCountType(type: string): boolean {
  return type === "tokenCount" || type.toLowerCase() === "tokencount";
}

/**
 * Append a normalized event with tokenCount coalescing and ring-buffer cap.
 * Compatible prior tokenCount snapshots (same identity key) are replaced in
 * place; all other event types remain append-only.
 */
export function retainSessionEvents(
  events: SessionViewportEvent[],
  next: SessionViewportEvent,
  cap: number = RING_BUFFER_CAP,
): SessionViewportEvent[] {
  let retained: SessionViewportEvent[];

  if (isTokenCountType(next.type)) {
    const key = tokenCountIdentityKey(next);
    const replaceAt = events.findIndex(
      (entry) => isTokenCountType(entry.type) && tokenCountIdentityKey(entry) === key,
    );
    if (replaceAt >= 0) {
      retained = events.slice();
      retained[replaceAt] = next;
    } else {
      retained = events.concat(next);
    }
  } else {
    retained = events.concat(next);
  }

  if (retained.length > cap) {
    return retained.slice(retained.length - cap);
  }
  return retained;
}

const EMPTY_VIEWPORT_EVENTS: SessionViewportEvent[] = [];

/**
 * This session's viewport events.
 *
 * Replaces a flat `events` list that held whichever session the cursor named,
 * which is why a second surface could not show its own viewport activity.
 */
export function viewportEventsForSession(
  state: { eventsBySession: Record<string, SessionViewportEvent[]> },
  sessionId: string | null,
): SessionViewportEvent[] {
  return state.eventsBySession[sessionKey(sessionId)] ?? EMPTY_VIEWPORT_EVENTS;
}

export const useViewportSessionEventStore = create<ViewportSessionEventStore>((set, get) => ({
  eventsBySession: {},

  forgetSession: (sessionId) =>
    set((state) => {
      const eventsBySession = { ...state.eventsBySession };
      delete eventsBySession[sessionId];
      return { eventsBySession };
    }),
  subscribed: false,
  ensureSubscribed: () => {
    if (get().subscribed) return;
    set({ subscribed: true });
    void listenExecutionEvents((event) => {
      const next = normalizeEvent(event);
      set((state) => {
        const key = sessionKey(next.sessionId);
        const retained = retainSessionEvents(state.eventsBySession[key] ?? [], next);
        return {
          eventsBySession: { ...state.eventsBySession, [key]: retained },
        };
      });
    }).catch(() => {
      set({ subscribed: false });
    });
  },
  ingestEvent: (event, timestamp) => {
    const next = normalizeEvent(event, timestamp);
    set((state) => {
      const key = sessionKey(next.sessionId);
      const retained = retainSessionEvents(state.eventsBySession[key] ?? [], next);
      return {
        eventsBySession: { ...state.eventsBySession, [key]: retained },
      };
    });
  },
  clearSessionEvents: (sessionId) => set((state) => ({
    eventsBySession: { ...state.eventsBySession, [sessionKey(sessionId)]: [] },
  })),
  sessionEventsForTab: (sessionId, tabId) =>
    viewportEventsForSession(get(), sessionId).filter((entry) => entry.tab === tabId),
  sessionStatusEvents: (sessionId) =>
    viewportEventsForSession(get(), sessionId).filter((entry) => entry.tab === "status"),
}));
