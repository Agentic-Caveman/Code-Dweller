import { useEffect, useState } from "react";
import { AlertTriangle, ShieldCheck } from "lucide-react";
import { listenExecutionEvents, type ExecutionEvent } from "../ipc/executionStream";
import { describeError } from "../lib/describeError";
import {
  autonomousAcknowledgeTamper,
  autonomousGetActionLogRecoveryOptions,
  autonomousGetSecurityState,
  autonomousResolveActionLogIncident,
  type ActionLogRecoveryOptions,
  type AutonomousSecurityState,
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
  const [acknowledging, setAcknowledging] = useState(false);
  const [acknowledgementError, setAcknowledgementError] = useState<string | null>(null);
  const [recoveryOptions, setRecoveryOptions] = useState<ActionLogRecoveryOptions | null>(null);
  const [showRecovery, setShowRecovery] = useState(false);
  const [confirmUnverified, setConfirmUnverified] = useState(false);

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
      setAcknowledgementError(null);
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

  const applyAutonomousState = (next: AutonomousSecurityState) => {
    setState((current) => current !== state
      ? current
      : next.tamperActive
        ? {
            tamperActive: true,
            source: next.source ?? "action-log",
            detail: next.detail ?? "Action-log integrity changed.",
            requiresAcknowledgement: next.requiresAcknowledgement !== false,
          }
        : null,
    );
  };

  const openRecovery = async () => {
    if (acknowledging) return;
    setAcknowledging(true);
    setAcknowledgementError(null);
    try {
      const options = await autonomousGetActionLogRecoveryOptions();
      setRecoveryOptions(options);
      setConfirmUnverified(false);
      setShowRecovery(true);
    } catch (error) {
      setAcknowledgementError(describeError(error));
    } finally {
      setAcknowledging(false);
    }
  };

  const resolveActionLog = async (allowUnverified: boolean) => {
    if (acknowledging || !recoveryOptions || !recoveryOptions.recoveryRequired) return;
    if (allowUnverified && !confirmUnverified) return;
    setAcknowledging(true);
    setAcknowledgementError(null);
    try {
      const next = await autonomousResolveActionLogIncident(recoveryOptions.incidentId, allowUnverified);
      setRecoveryOptions({ ...recoveryOptions, recoveryRequired: false });
      setConfirmUnverified(false);
      applyAutonomousState(next);
    } catch (error) {
      setAcknowledgementError(describeError(error));
    } finally {
      setAcknowledging(false);
    }
  };

  const acknowledge = async () => {
    if (acknowledging) return;
    setAcknowledging(true);
    setAcknowledgementError(null);
    try {
      if (isBroker) {
        const next = await permissionAcknowledgeTamper();
        setState((current) => current === state ? brokerTamperBannerStateFromSecurity(next) : current);
        return;
      }
      const next = await autonomousAcknowledgeTamper();
      applyAutonomousState(next);
    } catch (error) {
      setAcknowledgementError(describeError(error));
    } finally {
      setAcknowledging(false);
    }
  };

  const title = isBroker ? "Permission Integrity Compromised" : "Audit Log Integrity Warning";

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
            <div className="mono text-meta font-semibold uppercase tracking-[1.2px] text-[var(--status-red)]">{title}</div>
            <div className="truncate text-body font-semibold text-[var(--text-primary)]">{state.detail ?? "Integrity changed."}</div>
            {isBroker ? (
              <div className="mono text-meta text-[var(--text-secondary)]">Autonomous authority is suspended until broker recovery is verified and acknowledged.</div>
            ) : null}
            {acknowledgementError ? (
              <div role="alert" className="mono text-meta text-[var(--status-red)]">
                Acknowledgement failed: {acknowledgementError}
              </div>
            ) : null}
          </div>
        </div>
        <div className="flex shrink-0 items-center gap-2">
          {!isBroker && state.requiresAcknowledgement ? (
            <button
              type="button"
              data-security-tamper-resolve="true"
              onClick={() => void openRecovery()}
              disabled={acknowledging}
              className="rounded-panel border border-[rgba(217,85,85,0.48)] px-3 py-2 text-body font-semibold text-[var(--text-primary)]"
            >
              Resolve log
            </button>
          ) : null}
          {state.requiresAcknowledgement ? (
            <button
              type="button"
              data-security-tamper-acknowledge="true"
              onClick={() => void acknowledge()}
              disabled={acknowledging}
              className="flex h-9 shrink-0 items-center gap-2 rounded-panel border border-[rgba(217,85,85,0.48)] bg-[rgba(217,85,85,0.14)] px-3 text-body font-semibold text-[var(--text-primary)] hover:bg-[rgba(217,85,85,0.2)]"
            >
              <ShieldCheck size={14} />
              {acknowledging ? "Working…" : isBroker ? "Acknowledge" : "Verify & acknowledge"}
            </button>
          ) : (
            <span
              data-security-tamper-acknowledged="true"
              className="mono shrink-0 text-meta uppercase tracking-[1.2px] text-[var(--text-secondary)]"
            >
              Acknowledged — unresolved
            </span>
          )}
        </div>
      </div>
      {showRecovery && !isBroker && recoveryOptions ? (
        <div className="mx-auto mt-3 flex max-w-[1280px] flex-wrap items-center gap-3 border-t border-[rgba(217,85,85,0.3)] pt-3 text-body">
          {recoveryOptions.recoveryRequired ? (
            <>
              <span className="text-[var(--text-secondary)]">Both paths quarantine all available suspect bytes and start a new audit chain. Missing history cannot be authenticated or restored.</span>
              <button
                type="button"
                data-security-tamper-recover-verified="true"
                disabled={acknowledging}
                onClick={() => void resolveActionLog(false)}
                className="rounded-panel border border-[var(--border-primary)] px-3 py-2 font-semibold"
              >
                Verify prefix & recover
              </button>
              <label className="flex items-center gap-2 text-[var(--text-secondary)]">
                <input
                  type="checkbox"
                  data-security-tamper-unverified-confirm="true"
                  checked={confirmUnverified}
                  onChange={(event) => setConfirmUnverified(event.target.checked)}
                />
                I accept that historical log integrity cannot be verified.
              </label>
              <button
                type="button"
                data-security-tamper-recover-unverified="true"
                disabled={acknowledging || !confirmUnverified}
                onClick={() => void resolveActionLog(true)}
                className="rounded-panel border border-[rgba(217,85,85,0.48)] px-3 py-2 font-semibold"
              >
                Preserve available evidence & start fresh
              </button>
            </>
          ) : (
            <span data-security-tamper-recovery-ready="true">Recovery is already prepared. Verify & acknowledge to finish.</span>
          )}
        </div>
      ) : null}
    </div>
  );
}
