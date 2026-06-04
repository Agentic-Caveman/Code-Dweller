import { useSessionUiStore } from "./stores/sessionUiStore";
import { useTaskBoardStore } from "./stores/taskBoardStore";
import { usePulseStore } from "./stores/pulseStore";
import { usePermissionStore } from "./stores/permissionStore";
import { useChatHistoryStore } from "./stores/chatHistoryStore";
import { useStreamingMessageStore } from "./stores/streamingMessageStore";
import { listenExecutionEvents } from "./ipc/executionStream";

const stats = {
  stores: {
    sessionUiStore: 0,
    taskBoardStore: 0,
    pulseStore: 0,
    permissionStore: 0,
    chatHistoryStore: 0,
    streamingMessageStore: 0,
  },
  events: 0,
  timers: {
    setTimeoutCalls: 0,
    setIntervalCalls: 0,
    rafCalls: 0,
  }
};

let activeTimers = new Set<number>();
let activeRafs = new Set<number>();

interface IntervalTracker {
  id: number;
  stack: string;
  created: number;
  cleared: number;
  active: boolean;
}
let intervalTrackers: Record<string, IntervalTracker[]> = {};

function getCallsite(stack: string): string {
  const lines = stack.split('\n');
  const targetLine = lines.find(line => line.includes('.tsx') || line.includes('.ts') && !line.includes('diagnostics.ts'));
  return targetLine ? targetLine.trim() : stack.split('\n')[2] || 'unknown';
}

export function initDiagnostics() {
  console.log("=== STARTING DIAGNOSTICS ===");

  useSessionUiStore.subscribe(() => stats.stores.sessionUiStore++);
  useTaskBoardStore.subscribe(() => stats.stores.taskBoardStore++);
  usePulseStore.subscribe(() => stats.stores.pulseStore++);
  usePermissionStore.subscribe(() => stats.stores.permissionStore++);
  useChatHistoryStore.subscribe(() => stats.stores.chatHistoryStore++);
  useStreamingMessageStore.subscribe(() => stats.stores.streamingMessageStore++);

  listenExecutionEvents(() => {
    stats.events++;
  }).catch(() => {});

  const originalSetTimeout = window.setTimeout;
  const originalClearTimeout = window.clearTimeout;
  const originalSetInterval = window.setInterval;
  const originalClearInterval = window.clearInterval;
  const originalRaf = window.requestAnimationFrame;
  const originalCancelRaf = window.cancelAnimationFrame;

  window.setTimeout = function(handler: TimerHandler, timeout?: number, ...args: any[]) {
    stats.timers.setTimeoutCalls++;
    let id: number = 0;
    const wrappedHandler = typeof handler === 'function' ? function(...args2: any[]) {
      activeTimers.delete(id);
      return handler(...args2);
    } : handler;
    id = originalSetTimeout(wrappedHandler, timeout, ...args) as unknown as number;
    activeTimers.add(id);
    return id;
  } as typeof window.setTimeout;

  window.clearTimeout = function(id?: number) {
    if (id !== undefined) activeTimers.delete(id);
    originalClearTimeout(id);
  } as typeof window.clearTimeout;

  window.setInterval = function(handler: TimerHandler, timeout?: number, ...args: any[]) {
    stats.timers.setIntervalCalls++;
    const id = originalSetInterval(handler, timeout, ...args) as unknown as number;
    const callsite = getCallsite(new Error().stack || '');
    
    if (!intervalTrackers[callsite]) {
      intervalTrackers[callsite] = [];
    }
    intervalTrackers[callsite].push({
      id, stack: callsite, created: Date.now(), cleared: 0, active: true
    });

    return id;
  } as typeof window.setInterval;

  window.clearInterval = function(id?: number) {
    if (id !== undefined) {
      for (const callsite in intervalTrackers) {
        const trackers = intervalTrackers[callsite];
        const tracker = trackers.find(t => t.id === id);
        if (tracker && tracker.active) {
          tracker.active = false;
          tracker.cleared = Date.now();
        }
      }
    }
    originalClearInterval(id);
  } as typeof window.clearInterval;

  window.requestAnimationFrame = function(callback: FrameRequestCallback) {
    stats.timers.rafCalls++;
    const id = originalRaf(function(time) {
        activeRafs.delete(id);
        callback(time);
    });
    activeRafs.add(id);
    return id;
  } as typeof window.requestAnimationFrame;

  window.cancelAnimationFrame = function(id: number) {
    activeRafs.delete(id);
    originalCancelRaf(id);
  } as typeof window.cancelAnimationFrame;

  originalSetInterval(() => {
    console.log("--- IDLE STATS (5s window) ---");
    console.log("Stores Update Count:", JSON.stringify(stats.stores));
    console.log("Execution Events Count:", stats.events);
    console.log("Timer Registrations Count:", JSON.stringify(stats.timers));
    
    let activeIntervalsCount = 0;
    const intervalStats: Record<string, {created: number, cleared: number, active: number}> = {};
    for (const callsite in intervalTrackers) {
      const trackers = intervalTrackers[callsite];
      const created = trackers.length;
      const active = trackers.filter(t => t.active).length;
      const cleared = created - active;
      activeIntervalsCount += active;
      
      if (created > 0) {
        intervalStats[callsite] = { created, cleared, active };
      }
      // Reset for next window by keeping only active ones
      intervalTrackers[callsite] = trackers.filter(t => t.active);
    }
    
    console.log("INTERVAL CALLSITES (last 5s):", JSON.stringify(intervalStats, null, 2));

    console.log("Currently Active Loops:", JSON.stringify({
      setIntervals: activeIntervalsCount,
      setTimeouts: activeTimers.size,
      rafs: activeRafs.size
    }));

    // Reset counts
    for (let key in stats.stores) (stats.stores as any)[key] = 0;
    stats.events = 0;
    for (let key in stats.timers) (stats.timers as any)[key] = 0;
  }, 5000);
}
