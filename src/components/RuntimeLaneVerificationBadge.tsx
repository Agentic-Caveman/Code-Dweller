import { useEffect, useState } from "react";
import { runtimeLaneGetState, runtimeLaneRunProbe, type RuntimeLaneProbeSummary } from "../ipc/runtimeLane";
import { useModelControlStore } from "../stores/modelControlStore";

type RuntimeLaneView = "models";

interface RuntimeLaneBrowserSummary extends RuntimeLaneProbeSummary {
  runtimeStateLoaded: boolean;
  modelControlDomSurfaced: boolean;
}

let probePromise: Promise<RuntimeLaneBrowserSummary> | null = null;

function wait(ms: number): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

async function waitForRuntimePill(timeout = 7000): Promise<HTMLElement | null> {
  const deadline = Date.now() + timeout;
  while (Date.now() < deadline) {
    const element = document.querySelector<HTMLElement>("[data-runtime-lane-pill='true']");
    if (element) return element;
    await wait(120);
  }
  return null;
}

async function proveRuntimeLane(setActiveView: (view: RuntimeLaneView) => void): Promise<RuntimeLaneBrowserSummary> {
  const summary = await runtimeLaneRunProbe();
  const state = await runtimeLaneGetState();
  setActiveView("models");
  await useModelControlStore.getState().refresh().catch(() => undefined);
  await wait(350);
  const pill = await waitForRuntimePill();
  const proof = document.querySelector<HTMLElement>("[data-model-control-dom-proof='true']");
  const modelControlDomSurfaced = Boolean(
    pill &&
      proof &&
      pill.dataset.runtimeLane === state.resolved.lane &&
      pill.dataset.runtimeBinary === state.resolved.binaryFile &&
      pill.dataset.ffmpegAvailable === String(state.ffmpegAvailable) &&
      proof.dataset.runtimeLane === state.resolved.lane &&
      Number(proof.dataset.runtimeParallel ?? 0) === state.recommendedParallel,
  );
  return {
    ...summary,
    runtimeStateLoaded: state.chunk === "T-28" && state.storePath.startsWith(state.dataRoot),
    modelControlDomSurfaced,
    browserDomConfirmed: modelControlDomSurfaced,
  };
}

function runProbeOnce(setActiveView: (view: RuntimeLaneView) => void): Promise<RuntimeLaneBrowserSummary> {
  if (!probePromise) {
    probePromise = proveRuntimeLane(setActiveView).catch((error: unknown) => {
      probePromise = null;
      throw error;
    });
  }
  return probePromise;
}

function passes(summary: RuntimeLaneBrowserSummary | null) {
  return Boolean(
    summary &&
      summary.allLanesResolve &&
      summary.storePersisted &&
      summary.storeUnderDataRoot &&
      summary.probeSkippedWhenUnchanged &&
      summary.probeRunsOnChange &&
      summary.fallbackLaneUsed &&
      summary.recommendedParallelWritten &&
      summary.sidecarConsumesParallel &&
      summary.ffmpegDetectionPersisted &&
      summary.ffmpegAbsentFixtureSurfaces &&
      summary.wslRequiresOptIn &&
      summary.migrationNoticePathConfirmed &&
      summary.updateSuggestionOnlyOnChangedFailure &&
      summary.laneBinaryDeclared &&
      summary.firstRunNotDuplicated &&
      summary.runtimeStateLoaded &&
      summary.modelControlDomSurfaced &&
      summary.browserDomConfirmed,
  );
}

export function RuntimeLaneVerificationBadge({ setActiveView }: { setActiveView: (view: RuntimeLaneView) => void }) {
  const [summary, setSummary] = useState<RuntimeLaneBrowserSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runProbeOnce(setActiveView)
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "runtime lane probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, [setActiveView]);

  const ok = passes(summary);
  return (
    <div
      data-verification-badge="T-28"
      data-status={summary ? (ok ? "ok" : "error") : error ? "error" : "pending"}
      data-all-lanes={summary?.allLanesResolve ?? false}
      data-store={summary?.storePersisted ?? false}
      data-under-root={summary?.storeUnderDataRoot ?? false}
      data-skip={summary?.probeSkippedWhenUnchanged ?? false}
      data-change-probe={summary?.probeRunsOnChange ?? false}
      data-fallback={summary?.fallbackLaneUsed ?? false}
      data-parallel-written={summary?.recommendedParallelWritten ?? false}
      data-parallel-consumed={summary?.sidecarConsumesParallel ?? false}
      data-ffmpeg={summary?.ffmpegDetectionPersisted ?? false}
      data-ffmpeg-absent={summary?.ffmpegAbsentFixtureSurfaces ?? false}
      data-wsl={summary?.wslRequiresOptIn ?? false}
      data-migration={summary?.migrationNoticePathConfirmed ?? false}
      data-update-suggestion={summary?.updateSuggestionOnlyOnChangedFailure ?? false}
      data-binary={summary?.laneBinaryDeclared ?? false}
      data-first-run-not-duplicated={summary?.firstRunNotDuplicated ?? false}
      data-dom={summary?.browserDomConfirmed ?? false}
      data-lanes={summary?.resolvedLanes.join(",") ?? ""}
      className="fixed right-3 top-[2030px] z-[80] max-w-[920px] rounded-[8px] border border-[rgba(77,184,200,0.42)] bg-[rgba(8,16,28,0.9)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-cyan)]">Runtime lanes</span>
      {summary ? (
        <span>{ok ? "verified" : "check failed"}</span>
      ) : error ? (
        <span className="text-[var(--status-red)]">{error}</span>
      ) : (
        <span>checking...</span>
      )}
    </div>
  );
}
