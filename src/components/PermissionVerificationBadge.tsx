import { useEffect, useState } from "react";
import { permissionRunProbe, type PermissionProbeSummary } from "../ipc/permissions";
import { usePermissionStore } from "../stores/permissionStore";
import { isFreshVerificationTimestamp } from "./verificationFreshness";

type PermissionView = "settings";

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

function summaryPasses(summary: PermissionProbeSummary | null) {
  return Boolean(
    summary &&
      summary.brokerInitializesBeforeWindow &&
      summary.oncePermissionNotPersisted &&
      summary.sessionPermissionPersistsDuringSession &&
      summary.sessionPermissionGoneOnRestart &&
      summary.standingPermissionSurvivesRestart &&
      summary.standingPermissionHmacVerified &&
      summary.degradedModeAllowsOnceAndSession &&
      summary.degradedModeDisablesStanding &&
      summary.hmacKeyAbsentFromLogs &&
      summary.hmacKeyAbsentFromRenderer &&
      summary.runCommandSinglePermissionGate &&
      summary.runCommandGateCount === 1 &&
      summary.promptUiRendered &&
      summary.preapprovalPanelUsesCommands,
  );
}

async function fetchPermissionCache() {
  return fetchJson<PermissionProbeSummary>("/__codedweller/permission-verification-state");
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

async function proveDom(summary: PermissionProbeSummary, setActiveView: (view: PermissionView) => void): Promise<PermissionProbeSummary> {
  setActiveView("settings");
  await waitForElement("[data-autonomous-preapproval-panel]");

  const requestId = `browser-t15-${Date.now()}`;
  usePermissionStore.getState().enqueueRequest({
    type: "permissionRequested",
    requestId,
    actionType: "action:t15-browser-prompt",
    description: "T-15 browser prompt verification",
    suggestionPayload: { suggest: true, actionType: "action:t15-browser-prompt" },
  });
  await waitForElement("[data-permission-prompt='true']");
  const prompt = document.querySelector("[data-permission-prompt='true']");
  const scope = document.querySelector("[data-permission-scope='true']");
  const allow = document.querySelector("[data-permission-allow]");
  const deny = document.querySelector("[data-permission-deny]");
  usePermissionStore.getState().dismiss(requestId);
  await wait(100);

  const preapprovalPanel = document.querySelector("[data-autonomous-preapproval-panel='true']");
  const hardBoundaryCount = document.querySelectorAll("[data-hard-boundary-class]").length;

  return {
    ...summary,
    promptUiRendered: Boolean(prompt && scope && allow && deny),
    preapprovalPanelUsesCommands: summary.preapprovalPanelUsesCommands && Boolean(preapprovalPanel) && hardBoundaryCount >= 6,
  };
}

async function runProbe(setActiveView: (view: PermissionView) => void): Promise<PermissionProbeSummary> {
  if (hasTauriRuntime()) {
    const summary = await permissionRunProbe();
    return proveDom(summary, setActiveView);
  }
  const cached = await fetchPermissionCache();
  if (cached && isFreshVerificationTimestamp(cached.timestamp, CACHE_MAX_AGE_MS)) return proveDom(cached, setActiveView);
  const summary = await permissionRunProbe();
  return proveDom(summary, setActiveView);
}

export function PermissionVerificationBadge({ setActiveView }: { setActiveView: (view: PermissionView) => void }) {
  const [summary, setSummary] = useState<PermissionProbeSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    void runProbe(setActiveView)
      .then((nextSummary) => {
        if (!cancelled) setSummary(nextSummary);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "Permission probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, [setActiveView]);

  const passed = summaryPasses(summary);
  return (
    <div
      data-verification-badge="T-15"
      data-status={summary ? (passed ? "ok" : "error") : error ? "error" : "pending"}
      data-broker-init={summary?.brokerInitializesBeforeWindow ?? false}
      data-once={summary?.oncePermissionNotPersisted ?? false}
      data-session={Boolean(summary?.sessionPermissionPersistsDuringSession && summary?.sessionPermissionGoneOnRestart)}
      data-standing={Boolean(summary?.standingPermissionSurvivesRestart && summary?.standingPermissionHmacVerified)}
      data-degraded={Boolean(summary?.degradedModeAllowsOnceAndSession && summary?.degradedModeDisablesStanding)}
      data-hmac-key={Boolean(summary?.hmacKeyAbsentFromLogs && summary?.hmacKeyAbsentFromRenderer)}
      data-run-command={summary?.runCommandSinglePermissionGate ?? false}
      data-prompt={summary?.promptUiRendered ?? false}
      data-preapproval={summary?.preapprovalPanelUsesCommands ?? false}
      className="fixed right-3 top-[982px] z-[80] max-w-[680px] rounded-[8px] border border-[rgba(201,168,76,0.38)] bg-[rgba(8,14,24,0.88)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className="mr-2 text-[var(--accent-gold)]">Permissions</span>
      {summary ? <span>{passed ? "verified" : "check failed"}</span> : error ? <span className="text-[var(--status-red)]">{error}</span> : <span>checking...</span>}
    </div>
  );
}
