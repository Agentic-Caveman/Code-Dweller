import {
  inferenceResolveContextPressure,
  type ContextPressureDecision,
  type ContextPressureSnapshot,
  type TokenCountPayload,
} from "../ipc/inference";
import type { ExecutionEvent } from "../ipc/executionStream";

export interface LiveRequestPressureSnapshot {
  peakTokens: number;
  maxTokens: number;
  inputLimit?: number;
  triggerThreshold?: number;
  forcedThreshold?: number;
  liveRequestTokens?: number;
}

export type TokenCounterWarningEvent = 80 | 90;

export interface SessionTokenCountState {
  data: TokenCountPayload | null;
  warningEvents: TokenCounterWarningEvent[];
}

export function createSessionTokenCountSeed(
  sessionId: string | null | undefined,
  current: number,
  contextSize: number,
  contextMax: number | null | undefined,
  frontierCostUsd = 0,
): TokenCountPayload | null {
  const normalizedSessionId = sessionId?.trim();
  if (!normalizedSessionId || !contextMax || contextMax <= 0) return null;
  return {
    current: Number(current) || 0,
    max: contextMax,
    context_size: Number(contextSize) || 0,
    frontier_cost_usd: Number(frontierCostUsd) || 0,
    requestId: null,
    sessionId: normalizedSessionId,
    live_request: null,
  };
}

/**
 * Only a payload carrying one of this run's request ids may update the
 * tracker. The session owner remains an additional guard so a request id
 * cannot be reused across sessions.
 */
export function tokenCountPayloadBelongsToRun(
  payload: TokenCountPayload,
  ownerSessionId: string | null | undefined,
  foregroundRequestIds: ReadonlySet<string>,
): boolean {
  if (!payload.requestId || !foregroundRequestIds.has(payload.requestId)) return false;
  return (payload.sessionId ?? null) === (ownerSessionId ?? null);
}

export function tokenCountPayloadBelongsToSession(
  payload: TokenCountPayload,
  sessionId: string | null,
  foregroundRequestIds: ReadonlySet<string>,
): boolean {
  if ((payload.sessionId ?? null) !== sessionId) return false;
  // An active working request ATTRIBUTED TO A REQUEST must be attributed to
  // one of this surface's own foreground runs; another run's pressure is not
  // this meter's reading. A payload carrying no request id at all makes no
  // such claim — it is the session-scoped status reply, whose live block the
  // backend resolved from THIS session's accounting (background runs never
  // reach it), so it is attributed by session and admitted. Rejecting it is
  // what left a counter that mounted mid-turn with no boundary at all.
  if (payload.requestId && payload.live_request?.active && !foregroundRequestIds.has(payload.requestId)) {
    return false;
  }
  return !payload.requestId || foregroundRequestIds.has(payload.requestId);
}

export function mergeTokenCountPayload(
  previous: TokenCountPayload | null,
  next: TokenCountPayload,
): TokenCountPayload {
  return {
    ...next,
    requestId: next.requestId ?? previous?.requestId ?? null,
    sessionId: next.sessionId ?? previous?.sessionId ?? null,
    // Absence means "not recomputed" — retain the last boundary value. An
    // explicit live_request with active: false is the terminal removal signal.
    frontier_token_usage: next.frontier_token_usage ?? previous?.frontier_token_usage ?? null,
    frontier_cost: next.frontier_cost ?? previous?.frontier_cost ?? null,
    live_request: next.live_request ?? previous?.live_request ?? null,
    inputLimit: next.inputLimit ?? previous?.inputLimit ?? null,
    triggerThreshold: next.triggerThreshold ?? previous?.triggerThreshold ?? null,
    forcedThreshold: next.forcedThreshold ?? previous?.forcedThreshold ?? null,
    liveRequestTokens: next.liveRequestTokens ?? previous?.liveRequestTokens ?? null,
    kvMode: next.kvMode ?? previous?.kvMode ?? null,
    activeUnifiedContextUsage: next.activeUnifiedContextUsage ?? previous?.activeUnifiedContextUsage ?? null,
    totalUnifiedContextCapacity: next.totalUnifiedContextCapacity ?? previous?.totalUnifiedContextCapacity ?? null,
    contextScope: next.contextScope ?? previous?.contextScope ?? null,
    unifiedConsumers: next.unifiedConsumers ?? previous?.unifiedConsumers ?? null,
    slotConsumers: next.slotConsumers ?? previous?.slotConsumers ?? null,
    slotCapacity: next.slotCapacity ?? previous?.slotCapacity ?? null,
    contextComposition: next.contextComposition ?? previous?.contextComposition ?? null,
    sessionUsage: next.sessionUsage ?? previous?.sessionUsage ?? null,
  };
}

export function createSessionTokenCountStore() {
  const sessions = new Map<string | null, SessionTokenCountState>();

  return {
    observe(
      payload: TokenCountPayload,
      foregroundRequestIdsBySession: ReadonlyMap<string | null, ReadonlySet<string>>,
    ): boolean {
      const sessionId = payload.sessionId ?? null;
      const foregroundRequestIds = foregroundRequestIdsBySession.get(sessionId) ?? new Set<string>();
      if (!tokenCountPayloadBelongsToSession(payload, sessionId, foregroundRequestIds)) return false;

      const previous = sessions.get(sessionId);
      const data = mergeTokenCountPayload(previous?.data ?? null, payload);
      const percent = data.max > 0 ? Math.round((data.context_size / data.max) * 100) : 0;
      let warningEvents = previous?.warningEvents ?? [];
      if (percent < 80) {
        warningEvents = [];
      } else {
        if (percent >= 80 && !warningEvents.includes(80)) warningEvents = [...warningEvents, 80];
        if (percent >= 90 && !warningEvents.includes(90)) warningEvents = [...warningEvents, 90];
      }

      sessions.set(sessionId, { data, warningEvents });
      return true;
    },
    get(sessionId: string | null): SessionTokenCountState | null {
      return sessions.get(sessionId) ?? null;
    },
  };
}

export function createLiveRequestPressureTracker() {
  let peakTokens = 0;
  let maxTokens = 0;
  let inputLimit: number | undefined;
  let triggerThreshold: number | undefined;
  let forcedThreshold: number | undefined;
  let liveRequestTokens: number | undefined;

  return {
    observe(payload: TokenCountPayload) {
      const live = payload.live_request;
      maxTokens = Math.max(maxTokens, Number(payload.max) || 0);
      if (typeof payload.inputLimit === "number" && Number.isFinite(payload.inputLimit)) {
        inputLimit = Math.max(0, Number(payload.inputLimit));
      }
      if (typeof payload.triggerThreshold === "number" && Number.isFinite(payload.triggerThreshold)) {
        triggerThreshold = Math.max(0, Number(payload.triggerThreshold));
      }
      if (typeof payload.forcedThreshold === "number" && Number.isFinite(payload.forcedThreshold)) {
        forcedThreshold = Math.max(0, Number(payload.forcedThreshold));
      }
      if (typeof payload.liveRequestTokens === "number" && Number.isFinite(payload.liveRequestTokens)) {
        liveRequestTokens = Math.max(0, Number(payload.liveRequestTokens));
      }
      if (!live) return;
      if (live.active) {
        liveRequestTokens = payload.liveRequestTokens ?? (Number(live.tokens) || 0);
        peakTokens = Math.max(
          peakTokens,
          Number(live.tokens) || 0,
          Number(live.peakTokens) || 0,
          liveRequestTokens,
        );
      }
    },
    snapshot(): LiveRequestPressureSnapshot {
      return {
        peakTokens,
        maxTokens,
        ...(inputLimit == null ? {} : { inputLimit }),
        ...(triggerThreshold == null ? {} : { triggerThreshold }),
        ...(forcedThreshold == null ? {} : { forcedThreshold }),
        ...(liveRequestTokens == null ? {} : { liveRequestTokens }),
      };
    },
  };
}

export interface LiveRequestPressureCoordinatorOptions {
  ownerSessionId: string | null | undefined;
  foregroundRequestIds: ReadonlySet<string>;
  listenTokenCount: (
    handler: (payload: TokenCountPayload) => void,
  ) => Promise<() => void>;
  autoCompactEnabled: () => boolean;
  listenPressureBoundaries?: (
    handler: (event: ExecutionEvent) => void,
  ) => Promise<() => void>;
  resolvePressureBoundary?: (input: {
    sessionId: string;
    requestId: string;
    pressureCycleId: string;
    decision: ContextPressureDecision;
    continuationPayload?: string | null;
  }) => Promise<boolean>;
  onPressureBoundary?: (
    snapshot: ContextPressureSnapshot,
  ) => Promise<{
    decision: ContextPressureDecision;
    continuationPayload?: string | null;
  }>;
}

export function createLiveRequestPressureCoordinator({
  ownerSessionId,
  foregroundRequestIds,
  listenTokenCount,
  autoCompactEnabled,
  listenPressureBoundaries = async () => () => undefined,
  resolvePressureBoundary = inferenceResolveContextPressure,
  onPressureBoundary,
}: LiveRequestPressureCoordinatorOptions) {
  const tracker = createLiveRequestPressureTracker();
  let disposed = false;
  let started = false;
  let compactStarted = false;
  let unlisten: (() => void) | null = null;
  let unlistenPressure: (() => void) | null = null;
  const settledPressureCycles = new Set<string>();
  const pendingPressureBoundaries = new Map<string, ContextPressureSnapshot>();

  const pressureSnapshotFromEvent = (event: ExecutionEvent): ContextPressureSnapshot | null => {
    if (event.type !== "contextPressureBoundary") return null;
    const sessionId = typeof event.sessionId === "string" ? event.sessionId : null;
    const requestId = typeof event.requestId === "string" ? event.requestId : null;
    const pressureCycleId = typeof event.pressureCycleId === "string" ? event.pressureCycleId : null;
    if (!sessionId || !requestId || !pressureCycleId) return null;
    if (sessionId !== (ownerSessionId ?? null) || !foregroundRequestIds.has(requestId)) return null;
    const numberField = (key: string) => {
      const value = event[key];
      return typeof value === "number" && Number.isFinite(value) ? value : null;
    };
    const retainedTokens = numberField("retainedTokens");
    const projectedTokens = numberField("projectedTokens");
    const effectiveMax = numberField("effectiveMax");
    const triggerThreshold = numberField("triggerThreshold");
    const hardLimit = numberField("hardLimit");
    const continuityMode =
      event.continuityMode === "fullTranscript" || event.continuityMode === "replaceTools"
        ? event.continuityMode
        : null;
    if (
      retainedTokens == null ||
      projectedTokens == null ||
      effectiveMax == null ||
      triggerThreshold == null ||
      hardLimit == null
      || continuityMode == null
    ) {
      return null;
    }
    return {
      sessionId,
      requestId,
      pressureCycleId,
      retainedTokens,
      projectedTokens,
      nextRequestTokens: numberField("nextRequestTokens") ?? projectedTokens,
      projectedSessionTokens: numberField("projectedSessionTokens") ?? retainedTokens,
      temporaryToolTokens: numberField("temporaryToolTokens") ?? Math.max(0, projectedTokens - retainedTokens),
      effectiveMax,
      triggerThreshold,
      hardLimit,
      continuityMode,
      suggestedAction:
        typeof event.suggestedAction === "string"
          ? event.suggestedAction
          : "Use /compact or start a new session.",
    };
  };

  const settlePressureBoundary = async (snapshot: ContextPressureSnapshot) => {
    if (disposed || settledPressureCycles.has(snapshot.pressureCycleId)) return;
    settledPressureCycles.add(snapshot.pressureCycleId);
    pendingPressureBoundaries.set(snapshot.pressureCycleId, snapshot);
    let resolution: { decision: ContextPressureDecision; continuationPayload?: string | null };
    try {
      resolution = !autoCompactEnabled()
        ? { decision: "stop" }
        : onPressureBoundary
        ? await onPressureBoundary(snapshot)
        : { decision: "stop" };
    } catch {
      resolution = { decision: "stop" };
    }
    if (!disposed) {
      await resolvePressureBoundary({
        sessionId: snapshot.sessionId,
        requestId: snapshot.requestId,
        pressureCycleId: snapshot.pressureCycleId,
        decision: resolution.decision,
        continuationPayload: resolution.continuationPayload ?? null,
      }).catch(() => undefined);
    }
    pendingPressureBoundaries.delete(snapshot.pressureCycleId);
  };

  const observePressureBoundary = (event: ExecutionEvent) => {
    const snapshot = pressureSnapshotFromEvent(event);
    if (!snapshot) return;
    void settlePressureBoundary(snapshot);
  };

  const observe = (payload: TokenCountPayload) => {
    if (disposed || !tokenCountPayloadBelongsToRun(payload, ownerSessionId, foregroundRequestIds)) {
      return;
    }
    tracker.observe(payload);
  };

  return {
    async start() {
      if (disposed || started) return;
      started = true;
      const nextUnlisten = await listenTokenCount(observe);
      if (disposed) {
        nextUnlisten();
      } else {
        unlisten = nextUnlisten;
      }
      if (disposed) return;
      const nextPressureUnlisten = await listenPressureBoundaries(observePressureBoundary);
      if (disposed) {
        nextPressureUnlisten();
      } else {
        unlistenPressure = nextPressureUnlisten;
      }
    },
    snapshot(): LiveRequestPressureSnapshot {
      return tracker.snapshot();
    },
    async maybeRunAutoCompact(runAutoCompact: () => Promise<unknown>) {
      if (disposed || compactStarted || !autoCompactEnabled() || !shouldAutoCompactFromLiveRequest(tracker.snapshot())) {
        return;
      }
      compactStarted = true;
      await runAutoCompact();
    },
    dispose() {
      if (disposed) return;
      disposed = true;
      unlisten?.();
      unlisten = null;
      unlistenPressure?.();
      unlistenPressure = null;
      for (const snapshot of pendingPressureBoundaries.values()) {
        void resolvePressureBoundary({
          sessionId: snapshot.sessionId,
          requestId: snapshot.requestId,
          pressureCycleId: snapshot.pressureCycleId,
          decision: "stop",
          continuationPayload: null,
        }).catch(() => undefined);
      }
      pendingPressureBoundaries.clear();
      settledPressureCycles.clear();
    },
  };
}

export function shouldAutoCompactFromLiveRequest(pressure: LiveRequestPressureSnapshot): boolean {
  // The backend freezes the adaptive trigger for the request. A missing
  // trigger is an unavailable authority, not permission to recreate the old
  // raw-window 75% rule in the frontend.
  const threshold = pressure.triggerThreshold;
  return threshold != null && threshold > 0 && pressure.peakTokens >= threshold;
}
