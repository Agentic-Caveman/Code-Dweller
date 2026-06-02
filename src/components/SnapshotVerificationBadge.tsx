import { useEffect, useState } from "react";
import { runSnapshotProbe, type SnapshotProbeSummary } from "../ipc/snapshots";

async function fetchBrowserSnapshotState(): Promise<SnapshotProbeSummary> {
  const response = await fetch("/__codedweller/snapshot-verification-state", {
    cache: "no-store",
  });
  if (!response.ok) {
    throw new Error(`Snapshot verification bridge returned ${response.status}`);
  }
  return response.json() as Promise<SnapshotProbeSummary>;
}

let snapshotProbePromise: Promise<SnapshotProbeSummary> | null = null;

function runSharedSnapshotProbe(): Promise<SnapshotProbeSummary> {
  snapshotProbePromise ??= runSnapshotProbe().catch(() => fetchBrowserSnapshotState());
  return snapshotProbePromise;
}

export function SnapshotVerificationBadge() {
  const [summary, setSummary] = useState<SnapshotProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runSharedSnapshotProbe()
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "Snapshot probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, []);

  return (
    <div
      data-verification-badge="T-04"
      data-status={summary ? "ok" : error ? "error" : "pending"}
      data-manifest-has-fields={summary?.manifestHasFields ?? false}
      data-models-excluded={summary?.modelsExcluded ?? false}
      data-pre-restore-created={summary?.restoreCreatedPreSnapshot ?? false}
      data-restore-aborted={summary?.restoreAbortedOnPreSnapshotFailure ?? false}
      data-list-sorted={summary?.listSortedNewestFirst ?? false}
      data-snapshot-failed={summary?.snapshotFailedEventEmitted ?? false}
      className="fixed right-3 top-[148px] z-[80] max-w-[420px] rounded-[8px] border border-[rgba(201,168,76,0.38)] bg-[rgba(8,14,24,0.88)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-gold)]">Snapshots</span>
      {summary ? (
        <span>
          manifest {summary.manifestHasFields ? "yes" : "no"} · restore{" "}
          {summary.restoreCreatedPreSnapshot ? "safe" : "unsafe"} · abort{" "}
          {summary.restoreAbortedOnPreSnapshotFailure ? "yes" : "no"} · {summary.dataRoot}
        </span>
      ) : error ? (
        <span className="text-[var(--status-red)]">{error}</span>
      ) : (
        <span>checking...</span>
      )}
    </div>
  );
}
