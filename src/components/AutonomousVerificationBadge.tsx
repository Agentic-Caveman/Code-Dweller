import { useEffect, useState } from "react";
import { autonomousRunProbe, type AutonomousProbeSummary } from "../ipc/autonomous";
import { isFreshVerificationTimestamp } from "./verificationFreshness";

const CACHE_MAX_AGE_MS = 15 * 60 * 1000;

async function fetchJson<T>(path: string): Promise<T | null> {
  const response = await fetch(path, { cache: "no-store" });
  if (!response.ok) return null;
  return response.json() as Promise<T>;
}

function wait(ms: number): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

function summaryPasses(summary: AutonomousProbeSummary | null) {
  return Boolean(
    summary &&
      summary.hardBoundaryPromptsFafo &&
      summary.hardBoundaryPromptsAutonomous &&
      summary.offListAutonomousPrompts &&
      summary.fafoNonHardRunsSilently &&
      summary.destructivePreapprovalRequiresSnapshot &&
      summary.destructivePreapprovalAllowsWithSnapshot &&
      summary.actionLogChainValidatesOnRead &&
      summary.tamperedChainDetected &&
      summary.tamperBannerRendered &&
      summary.chainHeadStoredInKeyring &&
      summary.chainHeadFileAbsent &&
      summary.countdownAbsent,
  );
}

async function waitForElement(selector: string): Promise<Element | null> {
  const deadline = Date.now() + 20_000;
  while (Date.now() < deadline) {
    const element = document.querySelector(selector);
    if (element) return element;
    await wait(100);
  }
  return null;
}

async function fetchAutonomousCache() {
  return fetchJson<AutonomousProbeSummary>("/__codedweller/autonomous-verification-state");
}

async function proveDom(summary: AutonomousProbeSummary): Promise<AutonomousProbeSummary> {
  const banner = await waitForElement("[data-security-tamper-banner='true']");
  const ack = document.querySelector("[data-security-tamper-acknowledge='true']");
  return {
    ...summary,
    tamperBannerRendered: Boolean(banner && ack),
  };
}

async function runProbe(): Promise<AutonomousProbeSummary> {
  if (hasTauriRuntime()) return proveDom(await autonomousRunProbe());
  const cached = await fetchAutonomousCache();
  if (cached && isFreshVerificationTimestamp(cached.timestamp, CACHE_MAX_AGE_MS)) return proveDom(cached);
  return proveDom(await autonomousRunProbe());
}

export function AutonomousVerificationBadge() {
  const [summary, setSummary] = useState<AutonomousProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runProbe()
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "Autonomous probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, []);

  const passed = summaryPasses(summary);
  return (
    <div
      data-verification-badge="T-16"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-hard-fafo={summary?.hardBoundaryPromptsFafo ?? false}
      data-hard-autonomous={summary?.hardBoundaryPromptsAutonomous ?? false}
      data-off-list={summary?.offListAutonomousPrompts ?? false}
      data-fafo={summary?.fafoNonHardRunsSilently ?? false}
      data-destructive={Boolean(summary?.destructivePreapprovalRequiresSnapshot && summary?.destructivePreapprovalAllowsWithSnapshot)}
      data-chain={summary?.actionLogChainValidatesOnRead ?? false}
      data-tamper={summary?.tamperedChainDetected ?? false}
      data-banner={summary?.tamperBannerRendered ?? false}
      data-keyring={summary?.chainHeadStoredInKeyring ?? false}
      data-countdown={summary?.countdownAbsent ?? false}
      className="fixed right-3 top-[1030px] z-[80] max-w-[720px] rounded-[8px] border border-[rgba(217,85,85,0.38)] bg-[rgba(24,8,12,0.88)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--status-red)]">Autonomous</span>
      {summary ? <span>{passed ? "verified" : "check failed"}</span> : error ? <span className="text-[var(--status-red)]">{error}</span> : <span>checking...</span>}
    </div>
  );
}
