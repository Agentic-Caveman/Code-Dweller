import { useEffect, useRef, useState } from "react";
import { Cpu } from "lucide-react";
import { inferenceGetStatus, listenTokenCount, type TokenCountPayload } from "../../ipc/inference";
import { useChatHistoryStore } from "../../stores/chatHistoryStore";

const SOFT_WARNING_PERCENT = 80;
const HARD_WARNING_PERCENT = 90;
const AUTO_COMPACT_PERCENT = 75;

type TokenCounterSurface = "composer" | "popover";

interface TokenCounterProps {
  surface?: TokenCounterSurface;
}

function contextPercent(contextSize: number, max: number): number {
  return max > 0 ? Math.round((contextSize / max) * 100) : 0;
}

function formatNumber(value: number): string {
  return Math.round(value).toLocaleString();
}

function normalizePayload(payload: TokenCountPayload): TokenCountPayload {
  return {
    current: Number(payload.current) || 0,
    max: Number(payload.max) || 0,
    context_size: Number(payload.context_size) || 0,
    frontier_cost_usd: Number(payload.frontier_cost_usd) || 0,
  };
}

export function TokenCounter({ surface = "composer" }: TokenCounterProps) {
  const [data, setData] = useState<TokenCountPayload | null>(null);
  const [warningEvents, setWarningEvents] = useState<Array<80 | 90>>([]);
  const [autoCompactFired, setAutoCompactFired] = useState(false);
  const softWarningFired = useRef(false);
  const hardWarningFired = useRef(false);
  const autoCompactStarted = useRef(false);

  useEffect(() => {
    let cancelled = false;
    let unlisten: (() => void) | null = null;

    const applyPayload = (payload: TokenCountPayload) => {
      const next = normalizePayload(payload);
      const percent = contextPercent(next.context_size, next.max);
      setData(next);

      if (percent < AUTO_COMPACT_PERCENT) {
        autoCompactStarted.current = false;
        setAutoCompactFired(false);
      }
      if (percent >= AUTO_COMPACT_PERCENT) {
        setAutoCompactFired(true);
        const chat = useChatHistoryStore.getState();
        const hasUserMessage = chat.messages.some((message) => message.role === "user" && message.content.trim());
        if (!autoCompactStarted.current && hasUserMessage && !chat.isStreaming) {
          autoCompactStarted.current = true;
          void chat.runCompact("auto", "Automatic compact at 75% context.");
        }
      }

      if (percent < SOFT_WARNING_PERCENT) {
        softWarningFired.current = false;
        hardWarningFired.current = false;
        setWarningEvents([]);
        return;
      }

      if (percent >= SOFT_WARNING_PERCENT && !softWarningFired.current) {
        softWarningFired.current = true;
        setWarningEvents((events) => [...events, 80]);
      }

      if (percent >= HARD_WARNING_PERCENT && !hardWarningFired.current) {
        hardWarningFired.current = true;
        setWarningEvents((events) => [...events, 90]);
      }
    };

    void inferenceGetStatus()
      .then((status) => {
        if (cancelled || status.contextMax <= 0) return;
        applyPayload({
          current: status.cumulativeInferredTokens ?? 0,
          max: status.contextMax,
          context_size: status.contextUsed,
          frontier_cost_usd: status.frontierCostUsd ?? 0,
        });
      })
      .catch(() => undefined);

    void listenTokenCount((payload) => {
      if (!cancelled) applyPayload(payload);
    })
      .then((nextUnlisten) => {
        if (cancelled) {
          nextUnlisten();
        } else {
          unlisten = nextUnlisten;
        }
      })
      .catch(() => undefined);

    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, []);

  if (!data || data.max <= 0) return null;

  const percent = contextPercent(data.context_size, data.max);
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
      : "mb-2 rounded-[10px] border border-[rgba(var(--mode-accent-rgb),0.18)] bg-[rgba(12,12,14,0.34)] px-3 py-2";

  return (
    <div
      data-token-counter={surface}
      data-current={data.current}
      data-max={data.max}
      data-context-size={data.context_size}
      data-frontier-cost-usd={data.frontier_cost_usd}
      data-context-percent={percent}
      data-warning-80={warning80}
      data-warning-90={warning90}
      data-warning-events={warningEvents.join(",")}
      data-auto-compact={autoCompactFired}
      data-compact-behavior-target="true"
      className={rootClass}
    >
      <div className="flex min-w-0 items-center gap-2">
        <Cpu size={12} className="shrink-0 text-[var(--mode-accent)]" />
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
        <span className="mono shrink-0 text-[10px] font-semibold text-[var(--text-primary)]">
          {formatNumber(data.context_size)} / {formatNumber(data.max)} · {percent}%
        </span>
      </div>
      <div className="mono mt-1 flex min-w-0 items-center justify-between gap-3 text-[9.5px] font-semibold text-[var(--text-muted)]">
        <span>{formatNumber(data.current)} processed</span>
        <span>${data.frontier_cost_usd.toFixed(4)}</span>
      </div>
    </div>
  );
}
