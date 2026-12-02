import { LoaderCircle } from "lucide-react";
import type { PlacementEvidence } from "../../ipc/placementOptimization";

/** Never mistake a previous load's persisted receipt for the current load. */
export function currentPlacementEvidence(
  evidence: PlacementEvidence,
  modelId: string,
  previousAttemptId: string | null,
): PlacementEvidence | null {
  const attempt = evidence.attempt;
  return attempt && attempt.modelId === modelId && attempt.id !== previousAttemptId
    ? evidence : null;
}

const phaseLabels: Record<string, string> = {
  checking: "Checking configuration…",
  discovering: "Discovering placement candidates…",
  discovering_candidates: "Discovering placement candidates…",
  calibrating: "Calibrating GPU placement…",
  calibrating_ram: "Calibrating partial GPU / RAM placement…",
  cache_reused: "Reusing calibration…",
  reusing_calibration: "Reusing calibration…",
  validating_allocation: "Validating allocation…",
  identity_changed_at_launch: "Validating allocation…",
  loading: "Loading model…",
  loading_model: "Loading model…",
  ready: "Model ready",
  calibrated: "Calibration saved",
  interrupted: "Calibration interrupted",
  unsupported_runtime: "Adaptive runtime unavailable",
  unsupported_configuration: "Configuration not supported",
  cancelled: "Load cancelled",
  failed: "Placement failed",
  no_feasible_placement: "No verified adaptive placement",
  calibration_blocked: "Calibration blocked",
  calibration_failed: "Calibration failed",
  load_failed: "Model load failed",
  live_fit_rejected: "Adaptive placement rejected",
};

export function placementLoadLabel(evidence: PlacementEvidence | null): string {
  const status = evidence?.attempt?.status;
  return status ? phaseLabels[status] ?? "Loading model…" : "Loading model…";
}

const rejectionReasons: Record<string, string> = {
  unsupported_runtime: "Adaptive runtime unavailable.",
  unsupported_configuration: "Configuration not supported by adaptive fitting.",
  deferred: "Calibration deferred.",
  state_unavailable: "Calibration storage unavailable.",
  identity_unavailable: "Could not verify the calibration identity.",
};

export function isTerminalPlacementStatus(status: string | undefined): boolean {
  return !!status && (["ready", "failed", "cancelled", "interrupted", "no_feasible_placement",
    "calibration_blocked", "calibration_failed", "live_fit_rejected", "load_failed"].includes(status)
    || Object.prototype.hasOwnProperty.call(rejectionReasons, status));
}

function calibrationDuration(evidence: PlacementEvidence): string {
  const seconds = evidence.calibration?.calibration_seconds;
  return typeof seconds === "number" && Number.isFinite(seconds)
    ? ` in ${seconds.toFixed(1)} s` : "";
}

export function PlacementLoadStatus({ loading, evidence, elapsedSeconds }: {
  loading: boolean;
  evidence: PlacementEvidence | null;
  elapsedSeconds: number;
}) {
  const status = evidence?.attempt?.status;
  const rejection = status ? rejectionReasons[status] : undefined;
  let label = placementLoadLabel(evidence);
  let detail = "";
  if (status === "checking") {
    detail = "Validating configuration and looking for a compatible saved calibration.";
  } else if ((status === "discovering_candidates" || status === "discovering")) {
    detail = evidence?.attempt?.detail ?? "Finding placement configurations to evaluate.";
  } else if (status === "calibrating_ram") {
    detail = evidence?.attempt?.detail ?? "Full GPU trials failed. Benchmarking partial RAM offloading with the requested context and KV cache.";
  } else if (status === "calibrating") {
    detail = evidence?.attempt?.detail ?? "Benchmarking GPU placements before loading the model. Duration varies with the model and configuration.";
  } else if (status === "cache_reused" || status === "reusing_calibration") {
    detail = "Compatible placement measurements reused without benchmarking again.";
  } else if (status === "validating_allocation" || status === "identity_changed_at_launch") {
    detail = evidence?.attempt?.detail ?? "Checking the selected placement against current resources.";
  } else if ((status === "loading_model" || status === "loading")) {
    detail = evidence?.attempt?.detail ?? "The runtime is loading the selected model.";
  } else if (status === "ready") {
    detail = evidence?.attempt?.detail ?? "The runtime confirmed that the model is ready.";
  } else if (status === "calibrated" && evidence) {
    detail = `GPU placement calibrated${calibrationDuration(evidence)}.${loading ? " Loading model." : ""}`;
  } else if (status === "live_fit_rejected" && !evidence?.attempt?.ready) {
    label = "Adaptive placement rejected";
    detail = evidence?.attempt?.detail ?? "Saved placements no longer fit available memory. Model not launched.";
  } else if (status === "live_fit_rejected" || rejection) {
    label = phaseLabels[status ?? ""] ?? "Adaptive placement rejected";
    detail = evidence?.attempt?.detail ?? (rejection ? rejection + " Model not launched." : "Saved placements no longer fit available memory. Model not launched.");
  } else if (status === "cancelled") {
    detail = evidence?.attempt?.detail ?? "The model load was cancelled.";
  } else if (status === "load_failed") {
    detail = evidence?.attempt?.detail ?? "The runtime did not confirm that the model became ready.";
  } else if (status === "calibration_blocked" || status === "calibration_failed") {
    detail = evidence?.attempt?.detail ?? "Adaptive placement could not complete. Model not launched.";
  } else if (status === "no_feasible_placement") {
    detail = evidence?.attempt?.detail ?? "No tested candidate completed inference.";
  } else if (status === "failed") {
    detail = evidence?.attempt?.detail ?? "Adaptive placement failed. Model not launched.";
  } else if (status === "interrupted") {
    detail = evidence?.attempt?.detail ?? "Adaptive placement was interrupted.";
  }
  if (evidence?.attempt?.selectionSource === "measured_ram" && (status === "calibrated" || status === "cache_reused")) {
    label = "Verified partial GPU / RAM placement";
    detail = evidence.attempt.detail ?? detail;
  }
  const terminalStatus = isTerminalPlacementStatus(status);
  if (!loading && !terminalStatus && !evidence?.attempt?.ready) return null;
  if (!loading && evidence?.attempt?.ready && !detail && status !== "calibrated" && status !== "ready") return null;
  return (
    <div className="mt-2 rounded-panel border border-[var(--glass-border)] bg-[var(--glass-bg-faint)] px-3 py-2"
      data-placement-load-status={status ?? "loading"} role="status" aria-live="polite">
      <div className="flex items-center gap-2 text-body font-semibold text-[var(--text-primary)]">
        {loading && <LoaderCircle size={15} className="shrink-0 animate-spin text-[var(--accent-gold)]" aria-hidden="true" />}
        <span>{label}</span>
        {loading && <span className="mono ml-auto text-meta font-normal text-[var(--text-muted)]" aria-hidden="true">{elapsedSeconds} s elapsed</span>}
      </div>
      {detail && <p className="mb-0 mt-1 text-meta text-[var(--text-secondary)]">{detail}</p>}
      {evidence?.attempt?.ready && evidence.attempt.selected && <p className="mb-0 mt-1 text-meta text-[var(--text-secondary)]">Fitter-reported GPU split: {evidence.attempt.selected.join(":")}</p>}
    </div>
  );
}
