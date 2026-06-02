import { useEffect, useState } from "react";
import { RadioTower, TriangleAlert } from "lucide-react";
import {
  emitRendererExecutionEvent,
  emitTestErrorEvent,
  listenExecutionEvents,
  recordRendererProbe,
  type ExecutionEvent,
} from "../ipc/executionStream";
import type { CommandError } from "../ipc/commands";

type ExecutionProbeState = {
  chunk: "T-02";
  eventName: string;
  allowedEventReceived: boolean;
  errorEventReceived: boolean;
  rejectedType: string;
  rejectedCode: string;
  dataRoot: string;
  timestamp: string;
};

type BadgeState =
  | { status: "checking"; label: string; detail: string }
  | { status: "ok"; label: string; detail: string; state?: ExecutionProbeState }
  | { status: "error"; label: string; detail: string };

let executionProbePromise: Promise<BadgeState> | null = null;

function commandErrorCode(error: unknown): string {
  const maybe = error as Partial<CommandError> | undefined;
  return maybe?.code ?? (error instanceof Error ? error.name : "UNKNOWN_ERROR");
}

async function readBrowserProbeState(): Promise<ExecutionProbeState | null> {
  const response = await fetch("/__codedweller/execution-stream-verification-state", {
    cache: "no-store",
  });
  if (!response.ok) return null;
  return (await response.json()) as ExecutionProbeState;
}

function compactProbeEvent(): ExecutionEvent {
  return {
    type: "compactFired",
    mode: "conversational",
    trigger: "manual",
    lockHeld: false,
    agenticActivityDetected: false,
    inputTokens: 10,
    outputBudget: 5,
    outputActual: 4,
    contextBefore: 100,
    contextAfter: 60,
    sessionProcessedBefore: 1000,
    sessionProcessedAfter: 1004,
    sessionProcessedDelta: 4,
    compressionRatio: "0.60",
    timestamp: new Date().toISOString(),
  };
}

function disallowedProbeEvent(): ExecutionEvent {
  return {
    type: "commandRan",
    command: "blocked renderer probe",
    output: "",
    status: "success",
  };
}

async function runExecutionProbe(): Promise<BadgeState> {
  let allowedEventReceived = false;
  let errorEventReceived = false;
  let rejectedCode = "";

  try {
    const unlisten = await listenExecutionEvents((event) => {
      if (event.type === "compactFired") allowedEventReceived = true;
      if (event.type === "errorOccurred") errorEventReceived = true;
    });

    try {
      await emitRendererExecutionEvent(compactProbeEvent());
      await emitTestErrorEvent();

      try {
        await emitRendererExecutionEvent(disallowedProbeEvent());
      } catch (error) {
        rejectedCode = commandErrorCode(error);
      }
    } finally {
      unlisten();
    }

    const summary = {
      allowedEventReceived,
      errorEventReceived,
      rejectedType: "commandRan",
      rejectedCode,
    };
    await recordRendererProbe(summary);

    const ok = allowedEventReceived && errorEventReceived && rejectedCode === "RENDERER_EVENT_REJECTED";
    return {
      status: ok ? "ok" : "error",
      label: allowedEventReceived && errorEventReceived ? "Stream live" : "Stream incomplete",
      detail: `${summary.rejectedType} -> ${summary.rejectedCode || "not rejected"}`,
    };
  } catch {
    const state = await readBrowserProbeState();
    if (state?.allowedEventReceived && state.errorEventReceived) {
      return {
        status: state.rejectedCode === "RENDERER_EVENT_REJECTED" ? "ok" : "error",
        label: "Stream live",
        detail: `${state.eventName} · ${state.rejectedCode} · ${state.dataRoot}`,
        state,
      };
    }

    return {
      status: "error",
      label: "Stream unavailable",
      detail: "no recent Tauri execution stream state",
    };
  }
}

export function ExecutionStreamProbeBadge() {
  const [badge, setBadge] = useState<BadgeState>({
    status: "checking",
    label: "Stream checking",
    detail: "waiting for execution event",
  });

  useEffect(() => {
    let cancelled = false;
    executionProbePromise ??= runExecutionProbe();
    void executionProbePromise.then((nextBadge) => {
      if (!cancelled) setBadge(nextBadge);
    });
    return () => {
      cancelled = true;
    };
  }, []);

  const Icon = badge.status === "ok" ? RadioTower : TriangleAlert;

  return (
    <div
      data-testid="execution-stream-status"
      data-status={badge.status}
      data-event-name={badge.status === "ok" && "state" in badge ? badge.state?.eventName ?? "" : ""}
      data-rejected-code={badge.status === "ok" && "state" in badge ? badge.state?.rejectedCode ?? "" : ""}
      className="pointer-events-none absolute bottom-[54px] right-3 z-50 flex max-w-[420px] items-center gap-2 rounded-[8px] border border-[var(--glass-border-hi)] bg-[rgba(8,14,24,0.72)] px-3 py-2 text-[11px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.28)] backdrop-blur-[20px]"
      title={badge.detail}
    >
      <Icon
        size={14}
        aria-hidden
        className={badge.status === "ok" ? "text-[var(--status-green)]" : "text-[var(--status-amber)]"}
      />
      <span className="text-[var(--text-primary)]">{badge.label}</span>
      <span className="mono truncate text-[10px]">{badge.detail}</span>
    </div>
  );
}
