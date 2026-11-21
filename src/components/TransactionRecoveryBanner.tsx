import { useEffect, useState } from "react";
import { invoke } from "@tauri-apps/api/core";
import { AlertTriangle, X } from "lucide-react";

export interface TransactionRecoveryIncident {
  transactionId: string;
  status: string;
  reason: string;
  evidencePath: string;
  targetPaths: string[];
  logEventId?: string | null;
}

const dismissalKey = (transactionId: string) => `cd_transaction_recovery_dismissed:${transactionId}`;

/** Durable, read-only startup notice: quarantined changes never imply consent to delete. */
export function TransactionRecoveryBanner({ onOpenLogs }: { onOpenLogs: (eventIds: string[]) => void }) {
  const [incidents, setIncidents] = useState<TransactionRecoveryIncident[]>([]);
  const [loadFailed, setLoadFailed] = useState(false);
  const [dismissed, setDismissed] = useState(false);

  useEffect(() => {
    let active = true;
    void invoke<TransactionRecoveryIncident[]>("tool_loop_transaction_incidents")
      .then((result) => {
        if (!active) return;
        try {
          setIncidents(result.filter(({ transactionId }) => localStorage.getItem(dismissalKey(transactionId)) !== "1"));
        } catch {
          setIncidents(result);
        }
      })
      .catch((error) => {
        console.warn("[transaction-recovery] Could not load recovery notices:", error);
        if (active) setLoadFailed(true);
      });
    return () => { active = false; };
  }, []);

  if (dismissed || (incidents.length === 0 && !loadFailed)) return null;
  const eventIds = incidents.map((incident) => incident.logEventId).filter((id): id is string => Boolean(id));
  const canOpen = !loadFailed && eventIds.length > 0;
  const dismiss = () => {
    try {
      for (const { transactionId } of incidents) localStorage.setItem(dismissalKey(transactionId), "1");
    } catch { /* The notice can still be closed for this launch. */ }
    setDismissed(true);
  };
  return (
    <section
      data-transaction-recovery-incident="true"
      role="alert"
      className="fixed bottom-5 right-5 z-[140] w-[min(420px,calc(100vw-40px))] rounded-panel border border-[var(--status-amber)] bg-[var(--bg-elevated)] p-4 text-[var(--text-primary)] shadow-xl"
    >
      <button
        type="button"
        data-open-transaction-runtime-logs="true"
        disabled={!canOpen}
        onClick={() => { onOpenLogs(eventIds); dismiss(); }}
        className="block w-full rounded-control pr-7 text-left focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-[var(--status-amber)] disabled:cursor-default"
      >
        <span className="flex items-center gap-2 font-semibold">
          <AlertTriangle size={18} className="shrink-0 text-[var(--status-amber)]" />
          {loadFailed || !canOpen ? "Couldn't load file recovery details" : "An earlier file operation was interrupted"}
        </span>
        <span className="mt-2 block text-body text-[var(--text-secondary)]">
          {canOpen
            ? "Code Dweller started normally and left the remaining files alone."
            : "Code Dweller started normally, but the recovery details are unavailable."}
        </span>
        {canOpen && <span className="mt-2 block text-label font-semibold text-[var(--mode-accent)]">View details in Runtime Logs</span>}
      </button>
      <button
        type="button"
        aria-label="Dismiss file recovery notice"
        onClick={dismiss}
        className="absolute right-3 top-3 rounded-panel p-1 hover:bg-[var(--bg-hover)]"
      >
        <X size={18} />
      </button>
    </section>
  );
}
