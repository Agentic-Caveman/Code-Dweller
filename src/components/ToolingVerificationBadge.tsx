import { useEffect, useState } from "react";
import { toolsRunProbe, type ToolsProbeSummary } from "../ipc/tools";
import { isFreshVerificationTimestamp } from "./verificationFreshness";

const CACHE_MAX_AGE_MS = 15 * 60 * 1000;
let probePromise: Promise<ToolsProbeSummary> | null = null;

async function fetchJson<T>(path: string): Promise<T | null> {
  const response = await fetch(path, { cache: "no-store" });
  if (!response.ok) return null;
  return response.json() as Promise<T>;
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

function summaryPasses(summary: ToolsProbeSummary | null) {
  return Boolean(
    summary &&
      summary.registryListsAllTools &&
      summary.registryToolCount >= 19 &&
      summary.readFileExecutes &&
      summary.writeFileExecutes &&
      summary.toolLoopResetsPerTask &&
      summary.noProgressLoopTerminates &&
      summary.passCeilingAbsent &&
      summary.soulWriteBlocked &&
      summary.shellAllowlistEnforced &&
      summary.shellAllowlistAllowedCommand &&
      summary.nativeAndEnvelopeNormalizeIdentically &&
      summary.parsedArgsOnly &&
      summary.malformedTransportRejected &&
      summary.correctiveFeedbackTurn &&
      summary.arbitrationNativeOverEnvelope &&
      summary.toolsDisabledTreatsEnvelopeAsText &&
      summary.responsesHasNoEnvelopeFallback &&
      summary.promptInjectionToolOutputBoundary &&
      summary.diagnosticEventForwarded &&
      summary.browserDomConfirmed,
  );
}

async function runProbe(): Promise<ToolsProbeSummary> {
  const summary = hasTauriRuntime()
    ? await toolsRunProbe()
    : ((await fetchJson<ToolsProbeSummary>("/__codedweller/tooling-verification-state")) ?? (await toolsRunProbe()));
  if (!hasTauriRuntime() && !isFreshVerificationTimestamp(summary.timestamp, CACHE_MAX_AGE_MS)) {
    return toolsRunProbe();
  }
  return {
    ...summary,
    browserDomConfirmed: Boolean(document.querySelector("[data-verification-badge='T-16b']")),
  };
}

function runProbeOnce(): Promise<ToolsProbeSummary> {
  if (!probePromise) {
    probePromise = runProbe().catch((error: unknown) => {
      probePromise = null;
      throw error;
    });
  }
  return probePromise.then((summary) => ({
    ...summary,
    browserDomConfirmed: Boolean(document.querySelector("[data-verification-badge='T-16b']")),
  }));
}

export function ToolingVerificationBadge() {
  const [summary, setSummary] = useState<ToolsProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runProbeOnce()
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "Tooling probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const passed = summaryPasses(summary);
  return (
    <div
      data-verification-badge="T-16b"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-registry={summary?.registryListsAllTools ?? false}
      data-loop={Boolean(summary?.toolLoopResetsPerTask && summary?.noProgressLoopTerminates)}
      data-pass-ceiling={summary?.passCeilingAbsent ?? false}
      data-soul-block={summary?.soulWriteBlocked ?? false}
      data-shell={Boolean(summary?.shellAllowlistEnforced && summary?.shellAllowlistAllowedCommand)}
      data-transport={Boolean(summary?.nativeAndEnvelopeNormalizeIdentically && summary?.malformedTransportRejected)}
      data-arbitration={summary?.arbitrationNativeOverEnvelope ?? false}
      data-responses={summary?.responsesHasNoEnvelopeFallback ?? false}
      data-boundary={summary?.promptInjectionToolOutputBoundary ?? false}
      data-dom={summary?.browserDomConfirmed ?? false}
      className="fixed right-3 top-[1078px] z-[80] max-w-[760px] rounded-[8px] border border-[rgba(77,184,200,0.38)] bg-[rgba(8,20,24,0.88)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-cyan)]">Tools</span>
      {summary ? <span>{passed ? "verified" : "check failed"}</span> : error ? <span className="text-[var(--status-red)]">{error}</span> : <span>checking...</span>}
    </div>
  );
}
