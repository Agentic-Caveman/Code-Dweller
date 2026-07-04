import { create } from "zustand";
import { listenExecutionEvents, type ExecutionEvent } from "../ipc/executionStream";
import { eventTab, type ViewportTabId } from "../lib/viewportEventRouting";

const RING_BUFFER_CAP = 500;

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

function normalizeEvent(event: ExecutionEvent): SessionViewportEvent {
  return {
    event,
    tab: eventTab(event),
    timestamp: Date.now(),
    type: String(event.type ?? ""),
    taskId: stringField(event, "taskId", "task_id"),
    requestId: stringField(event, "requestId", "request_id"),
    hostMessageId: stringField(event, "hostMessageId", "host_message_id"),
  };
}

export const useViewportSessionEventStore = create<ViewportSessionEventStore>((set, get) => ({
  events: [],
  subscribed: false,
  ensureSubscribed: () => {
    if (get().subscribed) return;
    set({ subscribed: true });
    void listenExecutionEvents((event) => {
      set((state) => {
        const next = [...state.events, normalizeEvent(event)];
        if (next.length > RING_BUFFER_CAP) next.splice(0, next.length - RING_BUFFER_CAP);
        return { events: next };
      });
    }).catch(() => {
      set({ subscribed: false });
    });
  },
  clearSessionEvents: () => set({ events: [] }),
  sessionEventsForTab: (tabId) => get().events.filter((entry) => entry.tab === tabId),
  sessionStatusEvents: () => get().events.filter((entry) => entry.tab === "status"),
}));
