import { useEffect, useState } from "react";
import { runPanelVerificationProbe } from "../panels/panelController";
import type { PanelProbeSummary } from "../ipc/commands";

async function fetchBrowserPanelState(): Promise<PanelProbeSummary> {
  const response = await fetch("/__codedweller/panel-verification-state", {
    cache: "no-store",
  });
  if (!response.ok) {
    throw new Error(`Panel verification bridge returned ${response.status}`);
  }
  return response.json() as Promise<PanelProbeSummary>;
}

let panelProbePromise: Promise<PanelProbeSummary> | null = null;

function runSharedPanelProbe(): Promise<PanelProbeSummary> {
  panelProbePromise ??= runPanelVerificationProbe().catch(() => fetchBrowserPanelState());
  return panelProbePromise;
}

export function PanelVerificationBadge() {
  const [summary, setSummary] = useState<PanelProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runSharedPanelProbe()
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "Panel probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, []);

  return (
    <div
      data-verification-badge="T-02b"
      data-status={summary ? "ok" : error ? "error" : "pending"}
      data-detached-always-on-top={summary?.detachedAlwaysOnTop ?? false}
      data-position-persisted={summary?.positionPersisted ?? false}
      className="fixed right-3 top-[76px] z-[80] max-w-[360px] rounded-[8px] border border-[rgba(58,123,213,0.38)] bg-[rgba(8,14,24,0.88)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-blue)]">Panels</span>
      {summary ? (
        <span>
          dock-first · AOT {summary.detachedAlwaysOnTop ? "yes" : "no"} · persisted {summary.positionPersisted ? "yes" : "no"} ·{" "}
          {summary.dataRoot}
        </span>
      ) : error ? (
        <span className="text-[var(--status-red)]">{error}</span>
      ) : (
        <span>checking...</span>
      )}
    </div>
  );
}
