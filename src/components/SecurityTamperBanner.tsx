import { useEffect, useState } from "react";
import { AlertTriangle, ShieldCheck } from "lucide-react";
import { listenExecutionEvents, type ExecutionEvent } from "../ipc/executionStream";
import {
  autonomousAcknowledgeTamper,
  autonomousGetSecurityState,
  type AutonomousSecurityState,
} from "../ipc/autonomous";

function isSecurityTamperEvent(event: ExecutionEvent): event is ExecutionEvent & {
  source: string;
  detail: string;
  requiresAcknowledgement?: boolean;
} {
  return event.type === "securityTamperDetected" && typeof event.source === "string" && typeof event.detail === "string";
}

export function SecurityTamperBanner() {
  const [state, setState] = useState<AutonomousSecurityState | null>(null);

  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | null = null;
    void autonomousGetSecurityState()
      .then((next) => {
        if (active) setState(next);
      })
      .catch(() => undefined);
    void listenExecutionEvents((event) => {
      if (!isSecurityTamperEvent(event)) return;
      setState({
        tamperActive: true,
        source: event.source,
        detail: event.detail,
        requiresAcknowledgement: event.requiresAcknowledgement !== false,
      });
    }).then((nextUnlisten) => {
      unlisten = nextUnlisten;
    });
    return () => {
      active = false;
      unlisten?.();
    };
  }, []);

  if (!state?.tamperActive) return null;

  const acknowledge = async () => {
    const next = await autonomousAcknowledgeTamper();
    setState(next);
  };

  return (
    <div
      data-security-tamper-banner="true"
      data-source={state.source ?? "action-log"}
      data-requires-acknowledgement={state.requiresAcknowledgement}
      className="fixed left-0 right-0 top-0 z-[140] border-b border-[rgba(217,85,85,0.45)] bg-[rgba(45,10,14,0.96)] px-5 py-3 text-[var(--text-primary)] shadow-[0_16px_38px_rgba(0,0,0,0.42)] backdrop-blur-[18px]"
    >
      <div className="mx-auto flex max-w-[1280px] items-center justify-between gap-4">
        <div className="flex min-w-0 items-center gap-3">
          <AlertTriangle size={18} className="shrink-0 text-[var(--status-red)]" />
          <div className="min-w-0">
            <div className="mono text-[10px] font-semibold uppercase tracking-[1.2px] text-[var(--status-red)]">Security Tamper Detected</div>
            <div className="truncate text-[12px] font-semibold text-[var(--text-primary)]">{state.detail ?? "Action-log integrity changed."}</div>
          </div>
        </div>
        <button
          type="button"
          data-security-tamper-acknowledge="true"
          onClick={() => void acknowledge()}
          className="flex h-9 shrink-0 items-center gap-2 rounded-[8px] border border-[rgba(217,85,85,0.48)] bg-[rgba(217,85,85,0.14)] px-3 text-[12px] font-semibold text-[var(--text-primary)] hover:bg-[rgba(217,85,85,0.2)]"
        >
          <ShieldCheck size={14} />
          Acknowledge
        </button>
      </div>
    </div>
  );
}
