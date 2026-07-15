import { create } from "zustand";
import { listenExecutionEvents, type ExecutionEvent } from "../ipc/executionStream";
import { eventTab, type ViewportTabId } from "../lib/viewportEventRouting";

export const RING_BUFFER_CAP = 500;

export interface SessionViewportEvent {
  event: ExecutionEvent;
  tab: ViewportTabId;
  timestamp: number;
  type: string;
  taskId: string | null;
  requestId: string | null;
  hostMessageId: string | null;
}

interface ViewportSessionEventStore {
  events: SessionViewportEvent[];
  subscribed: boolean;
  ensureSubscribed: () => void;
  /** Test / direct ingest path — same retention rules as the live listener. */
  ingestEvent: (event: ExecutionEvent, timestamp?: number) => void;
  clearSessionEvents: () => void;
  sessionEventsForTab: (tabId: ViewportTabId) => SessionViewportEvent[];
  sessionStatusEvents: () => SessionViewportEvent[];
}

function stringField(event: ExecutionEvent, ...keys: string[]): string | null {
  for (const key of keys) {
    const value = event[key];
    if (typeof value === "string" && value.length > 0) return value;
  }
  return null;
}

export function normalizeEvent(
  event: ExecutionEvent,
  timestamp: number = Date.now(),
): SessionViewportEvent {
  return {
    event,
    tab: eventTab(event),
    timestamp,
    type: String(event.type ?? ""),
    taskId: stringField(event, "taskId", "task_id"),
    requestId: stringField(event, "requestId", "request_id"),
    hostMessageId: stringField(event, "hostMessageId", "host_message_id"),
  };
}

/**
 * Most-specific available request/session identity for superseding tokenCount
 * snapshots. Prefer requestId, then hostMessageId, then taskId, else a single
 * session-wide bucket (null ids).
 */
export function tokenCountIdentityKey(entry: {
  requestId: string | null;
  hostMessageId: string | null;
  taskId: string | null;
}): string {
  if (entry.requestId) return `request:${entry.requestId}`;
  if (entry.hostMessageId) return `hostMessage:${entry.hostMessageId}`;
  if (entry.taskId) return `task:${entry.taskId}`;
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

export const useViewportSessionEventStore = create<ViewportSessionEventStore>((set, get) => ({
  events: [],
  subscribed: false,
  ensureSubscribed: () => {
    if (get().subscribed) return;
    set({ subscribed: true });
    void listenExecutionEvents((event) => {
      set((state) => ({
        events: retainSessionEvents(state.events, normalizeEvent(event)),
      }));
    }).catch(() => {
      set({ subscribed: false });
    });
  },
  ingestEvent: (event, timestamp) => {
    set((state) => ({
      events: retainSessionEvents(state.events, normalizeEvent(event, timestamp)),
    }));
  },
  clearSessionEvents: () => set({ events: [] }),
  sessionEventsForTab: (tabId) => get().events.filter((entry) => entry.tab === tabId),
  sessionStatusEvents: () => get().events.filter((entry) => entry.tab === "status"),
}));
