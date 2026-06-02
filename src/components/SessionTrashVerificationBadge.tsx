import { useEffect, useState } from "react";
import { useSessionTrashStore } from "../stores/sessionTrashStore";
import type { SessionTrashProbeSummary } from "../ipc/sessions";

type SessionTrashView = "sessions" | "settings";

interface SessionTrashBrowserSummary extends SessionTrashProbeSummary {
  trashCollapsedByDefault: boolean;
  trashDomListsMetadata: boolean;
  trashActionsRendered: boolean;
  settingsDomConfirmed: boolean;
}

let probePromise: Promise<SessionTrashBrowserSummary> | null = null;

function wait(ms: number): Promise<void> {
  return new Promise((resolve) => window.setTimeout(resolve, ms));
}

function waitForElement(selector: string, timeoutMs = 8000): Promise<HTMLElement> {
  const started = Date.now();
  return new Promise((resolve, reject) => {
    const tick = () => {
      const element = document.querySelector<HTMLElement>(selector);
      if (element) {
        resolve(element);
        return;
      }
      if (Date.now() - started > timeoutMs) {
        reject(new Error(`Missing ${selector}`));
        return;
      }
      window.setTimeout(tick, 80);
    };
    tick();
  });
}

async function proveSessionTrash(setActiveView: (view: SessionTrashView) => void): Promise<SessionTrashBrowserSummary> {
  const summary = await useSessionTrashStore.getState().runVerificationProbe();

  setActiveView("sessions");
  await useSessionTrashStore.getState().refresh().catch(() => undefined);
  const section = await waitForElement("[data-session-trash-section='true']");
  const trashCollapsedByDefault = section.dataset.collapsed === "true";
  const toggle = await waitForElement("[data-session-trash-toggle]");
  if (section.dataset.collapsed === "true") {
    toggle.click();
    await wait(120);
  }
  const expanded = await waitForElement("[data-session-trash-section='true']");
  const cards = [...document.querySelectorAll<HTMLElement>("[data-trash-session-card]")];
  const trashDomListsMetadata =
    expanded.dataset.collapsed === "false" &&
    cards.length > 0 &&
    cards.every(
      (card) =>
        Boolean(card.dataset.trashId) &&
        Boolean(card.dataset.sessionId) &&
        Boolean(card.dataset.sessionTitle) &&
        Boolean(card.dataset.deletedAt) &&
        Number(card.dataset.sizeBytes ?? 0) > 0 &&
        Boolean(card.dataset.approximateSize),
    );
  const trashActionsRendered =
    Boolean(document.querySelector("[data-empty-trash][data-requires-confirmation='true']")) &&
    cards.every(
      (card) =>
        Boolean(card.querySelector("[data-trash-restore]")) &&
        Boolean(card.querySelector("[data-trash-permanent-delete][data-requires-confirmation='true']")),
    );

  setActiveView("settings");
  await useSessionTrashStore.getState().refreshSettings().catch(() => undefined);
  const settings = await waitForElement("[data-session-trash-settings-section='true']");
  const options = [...document.querySelectorAll<HTMLElement>("[data-session-trash-auto-purge-days]")].map(
    (option) => option.dataset.sessionTrashAutoPurgeDays,
  );
  const settingsDomConfirmed =
    settings.dataset.autoPurgeEnabled === "false" &&
    settings.dataset.autoPurgeDays === "30" &&
    options.includes("7") &&
    options.includes("30") &&
    options.includes("90") &&
    Boolean(document.querySelector("[data-session-trash-run-auto-purge]"));

  return {
    ...summary,
    trashCollapsedByDefault,
    trashDomListsMetadata,
    trashActionsRendered,
    settingsDomConfirmed,
  };
}

function runProbeOnce(setActiveView: (view: SessionTrashView) => void): Promise<SessionTrashBrowserSummary> {
  if (!probePromise) {
    probePromise = proveSessionTrash(setActiveView).catch((error: unknown) => {
      probePromise = null;
      throw error;
    });
  }
  return probePromise;
}

function passes(summary: SessionTrashBrowserSummary | null) {
  return Boolean(
    summary &&
      summary.trashViewListsAll &&
      summary.metadataCorrect &&
      summary.restoreMovesBackToActive &&
      summary.permanentDeleteRemovesFile &&
      summary.permanentDeleteNotRecoverable &&
      summary.emptyTrashClearsAfterConfirmation &&
      summary.autoPurgeSettingSaves &&
      summary.autoPurgeExecutes7 &&
      summary.autoPurgeExecutes30 &&
      summary.autoPurgeExecutes90 &&
      summary.snapshotBeforePermanentDelete &&
      summary.forcedSnapshotFailureAbortsDelete &&
      summary.typedRustCommandsOnly &&
      summary.rendererFsAccessAbsent &&
      summary.trashCollapsedByDefault &&
      summary.trashDomListsMetadata &&
      summary.trashActionsRendered &&
      summary.settingsDomConfirmed,
  );
}

export function SessionTrashVerificationBadge({ setActiveView }: { setActiveView: (view: SessionTrashView) => void }) {
  const [summary, setSummary] = useState<SessionTrashBrowserSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    runProbeOnce(setActiveView)
      .then((next) => {
        if (!cancelled) setSummary(next);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "Session trash probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, [setActiveView]);

  const ok = passes(summary);

  return (
    <div
      data-verification-badge="T-31a"
      data-status={summary ? (ok ? "ok" : "error") : error ? "error" : "pending"}
      data-trash-view={summary?.trashViewListsAll ?? false}
      data-metadata={summary?.metadataCorrect ?? false}
      data-restore={summary?.restoreMovesBackToActive ?? false}
      data-permanent-delete={summary?.permanentDeleteRemovesFile ?? false}
      data-not-recoverable={summary?.permanentDeleteNotRecoverable ?? false}
      data-empty-trash={summary?.emptyTrashClearsAfterConfirmation ?? false}
      data-auto-save={summary?.autoPurgeSettingSaves ?? false}
      data-auto-7={summary?.autoPurgeExecutes7 ?? false}
      data-auto-30={summary?.autoPurgeExecutes30 ?? false}
      data-auto-90={summary?.autoPurgeExecutes90 ?? false}
      data-snapshot={summary?.snapshotBeforePermanentDelete ?? false}
      data-snapshot-abort={summary?.forcedSnapshotFailureAbortsDelete ?? false}
      data-typed-rust={summary?.typedRustCommandsOnly ?? false}
      data-no-renderer-fs={summary?.rendererFsAccessAbsent ?? false}
      data-collapsed-default={summary?.trashCollapsedByDefault ?? false}
      data-dom-metadata={summary?.trashDomListsMetadata ?? false}
      data-dom-actions={summary?.trashActionsRendered ?? false}
      data-settings-dom={summary?.settingsDomConfirmed ?? false}
      className="fixed right-3 top-[2220px] z-[80] max-w-[940px] rounded-[8px] border border-[rgba(255,91,91,0.34)] bg-[rgba(20,8,12,0.88)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className={ok ? "text-[var(--status-green)]" : "text-[var(--status-red)]"}>Session Trash</span>
      <span className="ml-2">{ok ? "verified" : error ?? "checking"}</span>
    </div>
  );
}
