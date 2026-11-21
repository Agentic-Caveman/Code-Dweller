import { useEffect, useMemo } from "react";
import { Cpu } from "lucide-react";
import type { SessionUsagePayload, TokenCountPayload } from "../../ipc/inference";
import { useChatHistoryStoreForSurface } from "../../stores/chatHistoryContext";
import { useSessionRuntimeStore } from "../../stores/sessionRuntimeStore";
import { usePreferencesStore } from "../../stores/preferencesStore";
import { agentRunsFor, useAgentRunStore } from "../../stores/agentRunStore";
import type { AgentRunSession } from "../../ipc/agentRuns";
import {
  attachSessionContext,
  seedSessionContextFromChat,
  seedSessionContextFromStatus,
  sessionContextSeedEntry,
  useSessionContextEntry,
} from "../../stores/sessionContextStore";
import {
  formatTurnPerformanceFooter,
  sessionPerformanceAggregate,
} from "../../lib/turnPerformanceModel";
import {
  compositionRows,
  consumerLabel,
  formatSessionUsage,
  resolveContextProjection,
  scopeLabel,
  type ContextRouteView,
} from "./contextOccupancy";

const SOFT_WARNING_PERCENT = 80;
const HARD_WARNING_PERCENT = 90;

type TokenCounterSurface = "composer" | "popover";

interface TokenCounterProps {
  surface?: TokenCounterSurface;
}

function formatNumber(value: number): string {
  return Math.round(value).toLocaleString();
}

export function normalizePayload(payload: TokenCountPayload): TokenCountPayload {
  const displayedContext =
    payload.kvMode === "unified" && typeof payload.activeUnifiedContextUsage === "number"
      ? payload.activeUnifiedContextUsage
      : Number(payload.context_size) || 0;
  const displayedMax =
    payload.kvMode === "unified" && typeof payload.totalUnifiedContextCapacity === "number"
      ? payload.totalUnifiedContextCapacity
      : Number(payload.max) || 0;

  return {
    current: Number(payload.current) || 0,
    max: displayedMax,
    context_size: displayedContext,
    frontier_cost_usd: Number(payload.frontier_cost_usd) || 0,
    requestId: payload.requestId ?? null,
    sessionId: payload.sessionId ?? null,
    inputLimit: payload.inputLimit ?? null,
    triggerThreshold: payload.triggerThreshold ?? null,
    forcedThreshold: payload.forcedThreshold ?? null,
    liveRequestTokens: payload.liveRequestTokens ?? null,
    // Frontier Cache and Token Accounting Spec v0.2 §19.1 — optional
    // frontier-only projections; absent until a frontier pass finalizes.
    frontier_token_usage: payload.frontier_token_usage ?? null,
    frontier_cost: payload.frontier_cost ?? null,
    live_request: payload.live_request ?? null,
    kvMode: payload.kvMode ?? null,
    activeUnifiedContextUsage: payload.activeUnifiedContextUsage ?? null,
    totalUnifiedContextCapacity: payload.totalUnifiedContextCapacity ?? null,
    contextScope: payload.contextScope ?? null,
    unifiedConsumers: payload.unifiedConsumers ?? null,
    slotConsumers: payload.slotConsumers ?? null,
    slotCapacity: payload.slotCapacity ?? null,
    contextComposition: payload.contextComposition ?? null,
    sessionUsage: payload.sessionUsage ?? null,
  };
}

export function TokenCounter({ surface = "composer" }: TokenCounterProps) {
  const chatStore = useChatHistoryStoreForSurface();
  const chatSessionId = chatStore((state) => state.sessionId);
  const visibleSessionId = chatSessionId;
  const runtimeProjection = useSessionRuntimeStore((state) =>
    visibleSessionId ? state.bySession[visibleSessionId] : undefined,
  );
  const agentName = usePreferencesStore((state) => state.preferences?.agentName);
  const agentRunRows = useAgentRunStore((state) => agentRunsFor(state, visibleSessionId));
  const sessionTokenCount = chatStore((state) => state.tokenCount);
  const sessionContextSize = chatStore((state) => state.contextSize);
  const sessionModel = chatStore((state) => state.sessionModel);

  // The session's own context state, shared with every other surface that
  // shows occupancy. Unmounting this component takes the view away and leaves
  // the session's accounting exactly where it was, so reopening the popover
  // paints the current figures on its first frame instead of rebuilding them.
  const storedContext = useSessionContextEntry(visibleSessionId);
  // First paint: effects have not run yet, so fall back to the same figures the
  // seeding effect is about to store. Read straight off the store rather than
  // through the selector subscriptions above — a server/static render resolves
  // those against the store's INITIAL snapshot, which is blank, and the
  // counter would render nothing at all on that pass. This reads, it does not
  // write, so the render stays pure.
  const viewState =
    storedContext ??
    (() => {
      const current = chatStore.getState();
      return sessionContextSeedEntry(
        current.sessionId,
        current.tokenCount,
        current.contextSize,
        current.sessionModel?.contextMax,
      );
    })();

  // A numerator before any IPC resolves, from what the chat store already
  // holds. Never overwrites a live entry.
  useEffect(() => {
    seedSessionContextFromChat(
      visibleSessionId,
      sessionTokenCount,
      sessionContextSize,
      sessionModel?.contextMax,
    );
  }, [sessionContextSize, sessionModel?.contextMax, sessionTokenCount, visibleSessionId]);

  // Shared token-count subscription plus the mount status read. Both are
  // reference-counted in the store, so a second surface costs nothing and
  // neither surface can end up fresher than the other.
  useEffect(() => attachSessionContext(visibleSessionId), [visibleSessionId]);

  // A turn that ends between renders settles occupancy on the backend without
  // another token event, so re-read status when this session stops streaming.
  const runtimeStatus = runtimeProjection?.status ?? "idle";
  useEffect(() => {
    if (runtimeStatus === "idle") void seedSessionContextFromStatus(visibleSessionId);
  }, [runtimeStatus, visibleSessionId]);

  // Session-wide performance: aggregated from the per-turn measurements the
  // transcript already carries, so it needs no second accumulator and survives
  // a restart with the messages that persist them.
  const sessionPerformanceLine = useSessionPerformanceLine(chatStore, surface);

  const data = viewState?.data ?? null;
  const warningEvents = viewState?.warningEvents ?? [];
  const view = data ? resolveContextProjection(data) : null;
  if (!data || !view) return null;

  const percent = view.percent;
  const clampedPercent = Math.min(percent, 100);
  const warning80 = warningEvents.includes(80);
  const warning90 = warningEvents.includes(90);
  const barTone =
    percent >= HARD_WARNING_PERCENT
      ? "bg-[var(--status-red)]"
      : percent >= SOFT_WARNING_PERCENT
        ? "bg-[var(--status-amber)]"
        : "bg-[var(--status-green)]";
  const rootClass =
    surface === "popover"
      ? "w-full"
      : "mb-2 rounded-surface border border-[rgba(var(--mode-accent-rgb),0.18)] bg-[rgba(12,12,14,0.34)] px-3 py-2";

  return (
    <div
      data-token-counter={surface}
      data-context-scope={view.kind}
      data-current={data.current}
      data-max={view.max}
      data-context-size={view.used}
      data-frontier-cost-usd={data.frontier_cost_usd}
      data-context-percent={percent}
      data-input-limit={data.inputLimit ?? undefined}
      data-trigger-threshold={data.triggerThreshold ?? undefined}
      data-forced-threshold={data.forcedThreshold ?? undefined}
      data-warning-80={warning80}
      data-warning-90={warning90}
      data-warning-events={warningEvents.join(",")}
      data-compact-behavior-target="true"
      className={rootClass}
    >
      <div className="flex min-w-0 items-center gap-2">
        {surface !== "popover" && <Cpu size={12} className="shrink-0 text-[var(--mode-accent)]" />}
        <div
          role="progressbar"
          aria-valuemin={0}
          aria-valuemax={100}
          aria-valuenow={clampedPercent}
          aria-label="Current context occupancy"
          className="h-[4px] min-w-[64px] flex-1 overflow-hidden rounded-sm bg-[rgba(255,255,255,0.08)]"
        >
          <div className={`h-full rounded-sm ${barTone}`} style={{ width: `${clampedPercent}%` }} />
        </div>
        <span className="mono shrink-0 text-meta font-semibold text-[var(--text-primary)]">
          {formatNumber(view.used)} / {formatNumber(view.max)} · {percent}%
        </span>
      </div>
      {surface === "popover" ? (
        <ContextOccupancyDetails
          view={view}
          agentName={agentName}
          agentRunRows={agentRunRows}
          sessionPerformanceLine={sessionPerformanceLine}
          frontierCostUsd={data.frontier_cost_usd}
        />
      ) : (
        <div className="mono mt-1 flex min-w-0 items-center justify-between gap-3 text-label font-semibold text-[var(--text-muted)]">
          {/* Compact surfaces show usage beside the cost because they have no
              detail block. The popover has one, and rendering both printed the
              same cache/input/output line twice. */}
          <SessionUsageInline usage={view.sessionUsage} />
          <span>${data.frontier_cost_usd.toFixed(4)}</span>
        </div>
      )}
    </div>
  );
}

/** The per-agent rows behind the top-level occupancy, in the popover only.
 *
 *  UNIFIED: the rows are CONTRIBUTIONS to one shared pool — every attached
 *  surface observes the same pool total, and these explain who put what in.
 *  RESERVED: every row is an independent slot (`tokens / capacity`); this
 *  surface's meter is its own slot, not a pool total.
 *  FRONTIER: no per-agent rows — every agent owns a whole window, and no
 *  other agent's usage can appear on this one. */
function ContextOccupancyDetails({
  view,
  agentName,
  agentRunRows,
  sessionPerformanceLine,
  frontierCostUsd,
}: {
  view: ContextRouteView;
  agentName: string | null | undefined;
  agentRunRows: AgentRunSession[];
  sessionPerformanceLine: string | null;
  frontierCostUsd: number;
}) {
  const runLabels = useMemo(() => {
    const labels = new Map<string, string>();
    for (const run of agentRunRows) {
      if (run.sessionId && run.run?.displayName) labels.set(run.sessionId, run.run.displayName);
    }
    return labels;
  }, [agentRunRows]);
  const scope = scopeLabel(view);
  const composition = view.composition;
  const lastRequestOnly = composition?.source === "preparedRequest"
    && Math.abs(
      composition.systemPromptTokens + composition.toolsTokens + composition.messagesTokens - view.used,
    ) > 1_000;
  const usageLine = view.sessionUsage ? formatSessionUsage(view.sessionUsage) : null;

  return (
    <div className="mt-2 min-w-0">
      {composition ? (
        <div
          data-context-composition="true"
          title={composition.source === "retainedContext"
            ? "Estimated from the context retained after the completed turn. Retired tool results are excluded; full outputs remain retrievable."
            : "Estimated from the last model request. During a tool turn this can include temporary tool results that are no longer in the retained session context."}
          className="mono space-y-0.5 text-label font-semibold text-[var(--text-muted)]"
        >
          {lastRequestOnly ? (
            <div data-context-composition-stale="true" className="mb-1 font-normal text-[var(--text-secondary)]">
              Last request breakdown — may include temporary tool history
            </div>
          ) : null}
          {compositionRows(composition).map((row) => (
            <div
              key={row.label}
              data-composition-row={row.label}
              className="flex items-center justify-between gap-3"
            >
              <span>{row.label}</span>
              <span className="shrink-0">~{formatNumber(row.tokens)}</span>
            </div>
          ))}
        </div>
      ) : null}
      {scope ? (
        <div
          data-context-scope-label={scope}
          className="mono mt-2 text-micro font-semibold uppercase tracking-[1.2px] text-[var(--text-secondary)]"
        >
          {scope}
        </div>
      ) : null}
      {view.kind !== "frontier" && view.consumers.length > 0 ? (
        <div
          data-context-consumers="true"
          className="mono mt-1 space-y-0.5 text-label font-semibold text-[var(--text-muted)]"
        >
          {view.consumers.map((consumer) => (
            <div
              key={consumer.key}
              data-context-consumer={consumer.key}
              data-context-consumer-temporary={consumer.temporary}
              className="flex items-center justify-between gap-3"
            >
              <span className="truncate">{consumerLabel(consumer, agentName ?? "", runLabels)}</span>
              <span className="shrink-0">
                ~{formatNumber(consumer.tokens)}
                {view.kind === "reserved-slot" ? ` / ${formatNumber(view.slotCapacity)}` : ""}
              </span>
            </div>
          ))}
        </div>
      ) : null}
      {/* The turn footer's figures, summed over the whole session, above the
          session's cumulative usage and cost. Both describe the session rather
          than the current request, so they share one divider. */}
      {sessionPerformanceLine || usageLine ? (
        <div className="mono mt-2 space-y-0.5 border-t border-[var(--glass-border)] pt-1.5 text-label font-semibold text-[var(--text-muted)]">
          {sessionPerformanceLine ? (
            <div data-session-performance="true">{sessionPerformanceLine}</div>
          ) : null}
          {usageLine ? (
            <div data-session-usage="true">
              {usageLine} | ${frontierCostUsd.toFixed(4)}
            </div>
          ) : null}
        </div>
      ) : null}
    </div>
  );
}

/**
 * The session-wide performance line: the same rounds / Model / Tools / TTFT /
 * tok/s figures as the turn footer, summed over every settled turn in this
 * session.
 *
 * The source is the transcript's own per-turn measurements, so there is no
 * second accumulator that could drift from the turns it describes, and it
 * comes back after a restart with the messages that carry it. Computed only
 * for the popover — the compact surface has nowhere to show it, and walking
 * the message list on every composer render would be wasted work.
 */
function useSessionPerformanceLine(
  chatStore: ReturnType<typeof useChatHistoryStoreForSurface>,
  surface: TokenCounterSurface,
): string | null {
  const messages = chatStore((state) => state.messages);
  return useMemo(() => {
    if (surface !== "popover") return null;
    const footer = sessionPerformanceAggregate(messages.map((message) => message.turnPerformance));
    return footer ? formatTurnPerformanceFooter(footer) : null;
  }, [messages, surface]);
}

/** Session usage beside the cost line on compact surfaces; the popover shows
 *  the same data in ContextOccupancyDetails. Omitted entirely when the
 *  session has no authoritative usage yet. */
function SessionUsageInline({ usage }: { usage: SessionUsagePayload | null }) {
  if (!usage) return null;
  const line = formatSessionUsage(usage);
  if (!line) return null;
  return <span className="truncate" data-session-usage-inline="true">{line}</span>;
}
