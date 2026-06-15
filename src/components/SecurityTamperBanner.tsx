import { useEffect, useState } from "react";
import { AlertTriangle, ShieldCheck } from "lucide-react";
import { listenExecutionEvents, type ExecutionEvent } from "../ipc/executionStream";
import {
  autonomousAcknowledgeTamper,
  autonomousGetSecurityState,
} from "../ipc/autonomous";
import {
  permissionAcknowledgeTamper,
  permissionGetState,
} from "../ipc/permissions";

const PERMISSION_BROKER_SOURCE = "permission-broker";

export interface TamperBannerState {
  tamperActive: boolean;
  source: string;
  detail: string;
  requiresAcknowledgement: boolean;
}

export function brokerTamperBannerStateFromSecurity(security: {
  degraded: boolean;
  degradedReason?: string | null;
  tamperActive: boolean;
  reasonCode?: string | null;
  acknowledged?: boolean;
}): TamperBannerState | null {
  if (!security.tamperActive && !security.degraded) return null;
  return {
    tamperActive: true,
    source: PERMISSION_BROKER_SOURCE,
    detail:
      security.degradedReason ??
      security.reasonCode ??
      "Permission broker integrity could not be verified.",
    requiresAcknowledgement: !security.acknowledged,
  };
}

function isSecurityTamperEvent(event: ExecutionEvent): event is ExecutionEvent & {
  source: string;
  detail: string;
  requiresAcknowledgement?: boolean;
} {
  return event.type === "securityTamperDetected" && typeof event.source === "string" && typeof event.detail === "string";
}

export function SecurityTamperBanner() {
  const [state, setState] = useState<TamperBannerState | null>(null);

  useEffect(() => {
    let active = true;
    let unlisten: (() => void) | null = null;

    // Seed from both security surfaces on mount so an unresolved incident is
    // redisplayed after restart (broker integrity is re-detected at init and on
    // every read). The permission-broker incident takes precedence because its
    // suspension of autonomous authority is the more severe condition.
    void (async () => {
      const [broker, autonomous] = await Promise.allSettled([
        permissionGetState(),
        autonomousGetSecurityState(),
      ]);
      if (!active) return;
      if (broker.status === "fulfilled") {
        const brokerState = brokerTamperBannerStateFromSecurity(broker.value.security);
        if (brokerState) {
          setState(brokerState);
          return;
        }
      }
      if (autonomous.status === "fulfilled" && autonomous.value.tamperActive) {
        setState({
          tamperActive: true,
          source: autonomous.value.source ?? "action-log",
          detail: autonomous.value.detail ?? "Action-log integrity changed.",
          requiresAcknowledgement: autonomous.value.requiresAcknowledgement !== false,
        });
      }
    })();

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

  const isBroker = state.source === PERMISSION_BROKER_SOURCE;

  const acknowledge = async () => {
    if (isBroker) {
      const next = await permissionAcknowledgeTamper();
      setState(brokerTamperBannerStateFromSecurity(next));
      return;
    }
    const next = await autonomousAcknowledgeTamper();
    setState(
      next.tamperActive
        ? {
            tamperActive: true,
            source: next.source ?? "action-log",
            detail: next.detail ?? "Action-log integrity changed.",
            requiresAcknowledgement: next.requiresAcknowledgement !== false,
          }
        : null,
    );
  };

  const title = isBroker ? "Permission Integrity Compromised" : "Security Tamper Detected";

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
            <div className="mono text-[10px] font-semibold uppercase tracking-[1.2px] text-[var(--status-red)]">{title}</div>
            <div className="truncate text-[12px] font-semibold text-[var(--text-primary)]">{state.detail ?? "Integrity changed."}</div>
            {isBroker ? (
              <div className="mono text-[10px] text-[var(--text-secondary)]">Autonomous authority is suspended until broker recovery is verified and acknowledged.</div>
            ) : null}
          </div>
        </div>
        {state.requiresAcknowledgement ? (
          <button
            type="button"
            data-security-tamper-acknowledge="true"
            onClick={() => void acknowledge()}
            className="flex h-9 shrink-0 items-center gap-2 rounded-[8px] border border-[rgba(217,85,85,0.48)] bg-[rgba(217,85,85,0.14)] px-3 text-[12px] font-semibold text-[var(--text-primary)] hover:bg-[rgba(217,85,85,0.2)]"
          >
            <ShieldCheck size={14} />
            Acknowledge
          </button>
        ) : (
          <span
            data-security-tamper-acknowledged="true"
            className="mono shrink-0 text-[10px] uppercase tracking-[1.2px] text-[var(--text-secondary)]"
          >
            Acknowledged — unresolved
          </span>
        )}
      </div>
    </div>
  );
}
