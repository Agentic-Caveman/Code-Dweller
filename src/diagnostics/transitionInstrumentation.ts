import { invoke as tauriInvoke } from "@tauri-apps/api/core";
import { useEffect, useRef } from "react";
import { describeError } from "../lib/describeError";
import { recordUiLagInvokeEnd, recordUiLagInvokeStart } from "./uiLagFlightRecorder";

const PREFIX = "[transition-diag]";
const TRANSITION_WINDOW_MS = 12000;
const HEARTBEAT_MS = 500;

type ActiveTransition = {
  id: number;
  from: string;
  to: string;
  startedAt: number;
  lastHeartbeatAt: number;
  heartbeatTimer: number;
  endTimer: number;
  mountedComponents: Set<string>;
  activeInvokes: Map<number, { command: string; startedAt: number }>;
};

type ZustandSet<T> = {
  (partial: T | Partial<T> | ((state: T) => T | Partial<T>), replace?: false): void;
  (state: T | ((state: T) => T), replace: true): void;
};

let nextTransitionId = 0;
let nextInvokeId = 0;
let activeTransition: ActiveTransition | null = null;

function now() {
  return performance.now();
}

function elapsed(transition: ActiveTransition) {
  return Math.round(now() - transition.startedAt);
}

function activeInvokeSummary(transition: ActiveTransition) {
  return Array.from(transition.activeInvokes.values()).map((entry) => ({
    command: entry.command,
    durationMs: Math.round(now() - entry.startedAt),
  }));
}

function log(event: string, details: Record<string, unknown>) {
  console.log(`${PREFIX} ${event} ${JSON.stringify(details)}`);
}

function safeMeasure(name: string, startMark: string, endMark: string) {
  try {
    performance.measure(name, startMark, endMark);
  } catch {
    // Diagnostic-only; never let instrumentation alter app behavior.
  }
}

function clearTransitionTimers(transition: ActiveTransition) {
  window.clearInterval(transition.heartbeatTimer);
  window.clearTimeout(transition.endTimer);
}

function stopActiveTransition(reason: string) {
  const transition = activeTransition;
  if (!transition) return;
  clearTransitionTimers(transition);
  log("transition end", {
    id: transition.id,
    from: transition.from,
    to: transition.to,
    reason,
    elapsedMs: elapsed(transition),
    activeInvokes: activeInvokeSummary(transition),
    mountedComponents: Array.from(transition.mountedComponents),
  });
  activeTransition = null;
}

function startTransition(from: string, to: string) {
  if (activeTransition) stopActiveTransition("superseded");

  const id = ++nextTransitionId;
  const startMark = `transition:${id}:setActiveView:${from}->${to}:start`;
  performance.mark(startMark);

  const transition: ActiveTransition = {
    id,
    from,
    to,
    startedAt: now(),
    lastHeartbeatAt: now(),
    heartbeatTimer: 0,
    endTimer: 0,
    mountedComponents: new Set(),
    activeInvokes: new Map(),
  };

  transition.heartbeatTimer = window.setInterval(() => {
    const current = activeTransition;
    if (!current || current.id !== id) return;
    const at = now();
    log("heartbeat", {
      id,
      elapsedMs: Math.round(at - current.startedAt),
      sinceLastMs: Math.round(at - current.lastHeartbeatAt),
      activeInvokes: activeInvokeSummary(current),
      mountedComponents: Array.from(current.mountedComponents),
    });
    current.lastHeartbeatAt = at;
  }, HEARTBEAT_MS);

  transition.endTimer = window.setTimeout(() => {
    if (activeTransition?.id === id) stopActiveTransition("timeout");
  }, TRANSITION_WINDOW_MS);

  activeTransition = transition;
  log("transition start", { id, from, to });
  return { transition, startMark };
}

export function measureSetActiveView(from: string, to: string, applyView: () => void) {
  const { transition, startMark } = startTransition(from, to);
  const beforeMark = `transition:${transition.id}:setActiveView:before`;
  const afterMark = `transition:${transition.id}:setActiveView:after`;
  const paintMark = `transition:${transition.id}:setActiveView:nextPaint`;

  performance.mark(beforeMark);
  try {
    applyView();
  } finally {
    performance.mark(afterMark);
    safeMeasure(`setActiveView sync ${from}->${to}`, beforeMark, afterMark);
    safeMeasure(`setActiveView transition ${from}->${to}`, startMark, afterMark);
    log("setActiveView returned", {
      id: transition.id,
      from,
      to,
      durationMs: Math.round(now() - transition.startedAt),
    });
    window.requestAnimationFrame(() => {
      if (activeTransition?.id !== transition.id) return;
      performance.mark(paintMark);
      safeMeasure(`setActiveView next paint ${from}->${to}`, startMark, paintMark);
      log("setActiveView next paint", {
        id: transition.id,
        from,
        to,
        elapsedMs: elapsed(transition),
      });
    });
  }
}

export function useTransitionLifecycle(componentName: string, details?: Record<string, unknown>) {
  const detailsRef = useRef(details);
  detailsRef.current = details;

  useEffect(() => {
    const transition = activeTransition;
    if (transition) {
      transition.mountedComponents.add(componentName);
      log(`mount ${componentName}`, {
        id: transition.id,
        elapsedMs: elapsed(transition),
        details: detailsRef.current,
        mountedComponents: Array.from(transition.mountedComponents),
      });
    }
    return () => {
      const current = activeTransition;
      if (!current) return;
      current.mountedComponents.delete(componentName);
      log(`unmount ${componentName}`, {
        id: current.id,
        elapsedMs: elapsed(current),
        details: detailsRef.current,
        mountedComponents: Array.from(current.mountedComponents),
      });
    };
  }, [componentName]);
}

function describeStorePartial(partial: unknown, replace: unknown) {
  if (typeof partial === "function") return { kind: "function", replace: Boolean(replace) };
  if (partial && typeof partial === "object") {
    return { kind: "object", replace: Boolean(replace), keys: Object.keys(partial) };
  }
  return { kind: typeof partial, replace: Boolean(replace), value: partial };
}

function logStoreWrite(source: string, partial: unknown, replace: unknown) {
  const transition = activeTransition;
  if (!transition) return;
  log("sessionUiStore setState", {
    id: transition.id,
    elapsedMs: elapsed(transition),
    source,
    update: describeStorePartial(partial, replace),
  });
}

export function instrumentSessionUiSet<T>(set: ZustandSet<T>): ZustandSet<T> {
  return ((partial: unknown, replace?: boolean) => {
    if (typeof partial !== "function") {
      logStoreWrite("create-set", partial, replace);
      return (set as (partial: unknown, replace?: boolean) => void)(partial, replace);
    }

    return set((state: T) => {
      const result = (partial as (state: T) => unknown)(state);
      logStoreWrite("create-set", result, replace);
      return result as T | Partial<T>;
    }, replace as false | undefined);
  }) as ZustandSet<T>;
}

export function instrumentSessionUiStoreSetState<T extends { setState: ZustandSet<any> }>(store: T): T {
  const originalSetState = store.setState.bind(store);
  store.setState = ((partial: unknown, replace?: boolean) => {
    if (typeof partial !== "function") {
      logStoreWrite("external-setState", partial, replace);
      return (originalSetState as (partial: unknown, replace?: boolean) => void)(partial, replace);
    }

    return originalSetState((state: unknown) => {
      const result = (partial as (state: unknown) => unknown)(state);
      logStoreWrite("external-setState", result, replace);
      return result;
    }, replace as false | undefined);
  }) as T["setState"];
  return store;
}

export async function invoke<T>(command: string, args?: Record<string, unknown>): Promise<T> {
  const transition = activeTransition;
  const invokeId = ++nextInvokeId;
  const lagInvokeId = recordUiLagInvokeStart(command);
  const startedAt = now();

  if (transition) {
    transition.activeInvokes.set(invokeId, { command, startedAt });
    log("invoke start", {
      id: transition.id,
      invokeId,
      command,
      elapsedMs: elapsed(transition),
    });
  }

  try {
    const result = await tauriInvoke<T>(command, args);
    const current = activeTransition;
    if (transition || current) {
      log("invoke end", {
        id: transition?.id ?? current?.id,
        invokeId,
        command,
        durationMs: Math.round(now() - startedAt),
      });
    }
    recordUiLagInvokeEnd(lagInvokeId, "ok");
    return result;
  } catch (error) {
    const current = activeTransition;
    if (transition || current) {
      log("invoke error", {
        id: transition?.id ?? current?.id,
        invokeId,
        command,
        durationMs: Math.round(now() - startedAt),
        error: describeError(error),
      });
    }
    recordUiLagInvokeEnd(lagInvokeId, "error");
    throw error;
  } finally {
    transition?.activeInvokes.delete(invokeId);
  }
}
