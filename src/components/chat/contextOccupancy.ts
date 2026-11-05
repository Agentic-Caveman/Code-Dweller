// ---------------------------------------------------------------------------
// contextOccupancy — route-correct context occupancy projections.
//
// The context indicator answers ONE question: "how much of the context
// capacity available here is occupied right now?" What "capacity available
// here" means is a property of the PHYSICAL context system the active route
// runs on — and there are three, which must never be collapsed into one fake
// abstraction:
//
//   FRONTIER / API / SUBSCRIPTION ("agent")
//     Every agent and subagent owns its own model context window. Occupancy
//     is that agent's own model-visible context against its own window. A
//     worker consuming tokens never moves another surface's meter.
//
//   LOCAL UNIFIED ("unified_pool")
//     The loaded local model has ONE shared context/KV pool. Every surface
//     attached to that instance observes the SAME top-level occupancy — the
//     backend ledger's shared numerator — never its own contribution. The
//     per-agent rows explain contributions to the pool.
//
//   LOCAL RESERVED ("reserved_slot")
//     Each active agent owns a fixed reserved slot. The top-level meter is
//     the CURRENT surface's own slot against the per-slot capacity; the
//     per-agent rows are the other slots. Releasing a slot never moves
//     another slot.
//
// The backend/runtime is the authority: `contextScope` on the payload names
// the physical system, and this module only projects it. The frontend never
// reconstructs physical context ownership from incidental UI state.
//
// The occupancy numerator is MODEL-VISIBLE WORKING CONTEXT — what the model
// can see right now. It rises as the working request grows during a turn and
// falls when periodic synthesis/compaction retires active material.
// Cumulative processed tokens (`current`) are a separate session-usage metric
// and are never used as the occupancy numerator.
// ---------------------------------------------------------------------------

import type {
  ContextComposition,
  ConsumerOccupancy,
  SessionUsagePayload,
  TokenCountPayload,
} from "../../ipc/inference";

export type ContextRouteView =
  | FrontierContextView
  | UnifiedPoolContextView
  | ReservedSlotContextView;

interface SharedView {
  /** Occupied right now — the model-visible working context. */
  used: number;
  /** Capacity available in this physical system. */
  max: number;
  percent: number;
  composition: ContextComposition | null;
  sessionUsage: SessionUsagePayload | null;
}

/** Frontier/subscription: this surface's own whole context window. */
export interface FrontierContextView extends SharedView {
  kind: "frontier";
}

/** Local unified: one shared pool, identical numerator on every attached
 *  surface. `consumers` explains who contributes to it. */
export interface UnifiedPoolContextView extends SharedView {
  kind: "unified-pool";
  consumers: ConsumerOccupancy[];
}

/** Local reserved: this surface's own slot plus the other active slots. */
export interface ReservedSlotContextView extends SharedView {
  kind: "reserved-slot";
  consumers: ConsumerOccupancy[];
  slotCapacity: number;
}

/**
 * The model-visible working context of this payload: the retained context
 * once the turn's working request is gone, the larger of retained and the
 * in-flight request while it is active. This is what the meter displays —
 * the old split (retained row + "NEXT REQUEST" row) is folded into this one
 * number, which is the only quantity the indicator was ever about.
 */
export function modelVisibleContextTokens(data: TokenCountPayload): number {
  const retained = Math.max(0, Number(data.context_size) || 0);
  const live = data.live_request;
  if (!live?.active) return retained;
  const liveTokens = Math.max(0, Number(live.tokens) || 0);
  return Math.max(retained, liveTokens);
}

export function percentOf(used: number, max: number): number {
  return max > 0 ? Math.round((used / max) * 100) : 0;
}

/**
 * Project a token-count payload onto the physical context system the backend
 * says this surface is displaying.
 *
 * The `contextScope` field is the authority. `kvMode` is the fallback signal
 * for payloads emitted by runtimes that predate the explicit scope field —
 * both were written by the backend ledger, never inferred here.
 */
export function resolveContextProjection(data: TokenCountPayload): ContextRouteView | null {
  const max = Math.max(0, Number(data.max) || 0);
  if (max <= 0) return null;
  const composition = data.contextComposition ?? null;
  const sessionUsage = data.sessionUsage ?? null;

  const scope =
    data.contextScope ??
    (data.kvMode === "unified" && data.activeUnifiedContextUsage != null
      ? "unified_pool"
      : data.kvMode === "reserved"
        ? "reserved_slot"
        : "agent");

  if (
    scope === "unified_pool" &&
    data.activeUnifiedContextUsage != null &&
    data.totalUnifiedContextCapacity != null &&
    data.totalUnifiedContextCapacity > 0
  ) {
    const used = Math.max(0, Number(data.activeUnifiedContextUsage) || 0);
    return {
      kind: "unified-pool",
      used,
      max: Number(data.totalUnifiedContextCapacity) || 0,
      percent: percentOf(used, Number(data.totalUnifiedContextCapacity) || 0),
      composition,
      sessionUsage,
      consumers: data.unifiedConsumers ?? [],
    };
  }

  if (scope === "reserved_slot") {
    const used = modelVisibleContextTokens(data);
    const slotCapacity =
      data.slotCapacity != null && data.slotCapacity > 0
        ? Number(data.slotCapacity)
        : max;
    return {
      kind: "reserved-slot",
      used,
      max: slotCapacity,
      percent: percentOf(used, slotCapacity),
      composition,
      sessionUsage,
      consumers: data.slotConsumers ?? [],
      slotCapacity,
    };
  }

  const used = modelVisibleContextTokens(data);
  return {
    kind: "frontier",
    used,
    max,
    percent: percentOf(used, max),
    composition,
    sessionUsage,
  };
}

/** The scope label row above the per-agent breakdown, e.g.
 *  "SHARED POOL · 3 ACTIVE AGENTS" / "RESERVED PER SLOT · 3 ACTIVE AGENTS".
 *  Empty when there are no agent rows to explain. */
export function scopeLabel(view: ContextRouteView): string | null {
  switch (view.kind) {
    case "unified-pool":
      return view.consumers.length > 0
        ? `shared pool · ${view.consumers.length} active agent${view.consumers.length === 1 ? "" : "s"}`
        : null;
    case "reserved-slot":
      return view.consumers.length > 0
        ? `reserved per slot · ${view.consumers.length} active agent${view.consumers.length === 1 ? "" : "s"}`
        : null;
    default:
      return null;
  }
}

/** Cumulative session-level model usage line, e.g.
 *  "Cache hit 97% | Input 28.1M · Output 48.6K".
 *
 * Cache hit is MODEL PROMPT-CACHE / KV-CACHE REUSE. The payload's
 * `sessionUsage.cacheHitPercent` comes only from a truthful authority (the
 * llama.cpp runtime's KV-reuse timings, or a provider-reported cached-input
 * breakdown). Code Dweller's internal tool-loop `cache_hits` counter —
 * reused tool results like read_file/search_files — is a different metric
 * with a similar name and is never wired into this figure; when no truthful
 * authority exists the cache segment is omitted entirely.
 */
export function formatSessionUsage(usage: SessionUsagePayload): string | null {
  const input = Math.max(0, Number(usage.inputTokens) || 0);
  const output = Math.max(0, Number(usage.outputTokens) || 0);
  if (input <= 0 && output <= 0) return null;
  const parts: string[] = [];
  if (
    usage.cacheHitPercent != null &&
    Number.isFinite(usage.cacheHitPercent) &&
    usage.cacheHitPercent >= 0
  ) {
    parts.push(`Cache hit ${Math.round(usage.cacheHitPercent)}%`);
  }
  parts.push(`Input ${formatCompactTokens(input)} · Output ${formatCompactTokens(output)}`);
  return parts.join(" | ");
}

/** Compact token formatting for session usage: 28.1M / 48.6K / 973. */
export function formatCompactTokens(tokens: number): string {
  const value = Math.max(0, Math.floor(tokens));
  if (value >= 1_000_000) {
    const millions = value / 1_000_000;
    return `${millions >= 100 ? Math.round(millions) : Math.round(millions * 10) / 10}M`;
  }
  if (value >= 1_000) {
    const thousands = value / 1_000;
    return `${thousands >= 100 ? Math.round(thousands) : Math.round(thousands * 10) / 10}K`;
  }
  return value.toLocaleString();
}

/** Composition rows for the context popover, largest-last to match the
 *  example layout. Only meaningful values are listed; the estimates row is
 *  labelled at the point of use. */
export function compositionRows(composition: ContextComposition): {
  label: string;
  tokens: number;
}[] {
  const rows = [
    { label: "System prompt", tokens: Math.max(0, Number(composition.systemPromptTokens) || 0) },
    { label: "Tools", tokens: Math.max(0, Number(composition.toolsTokens) || 0) },
    { label: "Messages", tokens: Math.max(0, Number(composition.messagesTokens) || 0) },
  ];
  return rows;
}

/** Resolve a consumer key to a display label. The main session is the agent
 *  itself ("Caveman" by default); agent runs carry backend-owned names
 *  (e.g. "RESEARCH 3") resolved from the run roster. */
export function consumerLabel(
  consumer: ConsumerOccupancy,
  agentName: string,
  runLabels: ReadonlyMap<string, string>,
): string {
  const runLabel = runLabels.get(consumer.key);
  if (runLabel) return runLabel;
  if (!consumer.temporary) return agentName || "Agent";
  // A temporary worker with no roster entry (e.g. a background lane) shows a
  // stable short id rather than a raw session key.
  return `Worker ${consumer.key.slice(0, 6)}`;
}
