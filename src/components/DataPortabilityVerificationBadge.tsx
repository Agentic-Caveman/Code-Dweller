import { useEffect, useState } from "react";
import { useDataPortabilityStore } from "../stores/dataPortabilityStore";
import type { DataPortabilityProbeSummary } from "../ipc/dataPortability";

type DataPortabilityView = "settings";

interface DataPortabilityBrowserSummary extends DataPortabilityProbeSummary {
  settingsDomConfirmed: boolean;
  selectiveDefaultsRendered: boolean;
  destructiveConfirmationRendered: boolean;
  reportSurfaceRendered: boolean;
}

let probePromise: Promise<DataPortabilityBrowserSummary> | null = null;

function waitForElement(selector: string, timeoutMs = 9000): Promise<HTMLElement> {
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

async function proveDataPortability(
  setActiveView: (view: DataPortabilityView) => void,
): Promise<DataPortabilityBrowserSummary> {
  const summary = await useDataPortabilityStore.getState().runVerificationProbe();
  setActiveView("settings");
  await useDataPortabilityStore.getState().refreshDefaults().catch(() => undefined);

  const section = await waitForElement("[data-data-portability-section='true']");
  const rows = [...document.querySelectorAll<HTMLElement>("[data-import-category]")];
  const safeDefault = (row: HTMLElement) => {
    const category = row.dataset.importCategory;
    const choice = row.dataset.defaultChoice;
    if (category === "caveman" || category === "ttsVoiceReference" || category === "settings") {
      return choice === "skip";
    }
    return choice === "add";
  };
  const selectiveDefaultsRendered =
    rows.length === 9 &&
    rows.every((row) => Boolean(row.dataset.choices) && safeDefault(row)) &&
    rows.some((row) => row.dataset.choices?.includes("merge")) &&
    rows.some((row) => row.dataset.choices?.includes("skip"));

  return {
    ...summary,
    settingsDomConfirmed:
      section.dataset.dialogPlugin === "true" &&
      section.dataset.typedCommands === "true" &&
      section.dataset.archiveIo === "rust",
    selectiveDefaultsRendered,
    destructiveConfirmationRendered: Boolean(
      document.querySelector("[data-import-full-overwrite][data-requires-confirmation='true']"),
    ),
    reportSurfaceRendered: Boolean(document.querySelector("[data-import-report]")),
  };
}

function runProbeOnce(setActiveView: (view: DataPortabilityView) => void): Promise<DataPortabilityBrowserSummary> {
  if (!probePromise) {
    probePromise = proveDataPortability(setActiveView).catch((error: unknown) => {
      probePromise = null;
      throw error;
    });
  }
  return probePromise;
}

function passes(summary: DataPortabilityBrowserSummary | null) {
  return Boolean(
    summary &&
      summary.exportValidZip &&
      summary.archiveContainsAllCategories &&
      summary.manifestPresentCorrect &&
      summary.fullOverwriteReplacesAllData &&
      summary.snapshotBeforeFullOverwrite &&
      summary.forcedSnapshotFailureAbortsOverwrite &&
      summary.selectiveDefaultsSafe &&
      summary.allSelectiveChoicesExecute &&
      summary.addSuffixesDuplicateIds &&
      summary.mergeConflictReportGenerated &&
      summary.postImportReportAccurate &&
      summary.freshInstallImportWorks &&
      summary.saveOpenUsesTauriDialogPlugin &&
      summary.typedRustCommandsOnly &&
      summary.archiveIoRustOwned &&
      summary.settingsDomConfirmed &&
      summary.selectiveDefaultsRendered &&
      summary.destructiveConfirmationRendered &&
      summary.reportSurfaceRendered,
  );
}

export function DataPortabilityVerificationBadge({
  setActiveView,
}: {
  setActiveView: (view: DataPortabilityView) => void;
}) {
  const [summary, setSummary] = useState<DataPortabilityBrowserSummary | null>(null);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    let cancelled = false;
    runProbeOnce(setActiveView)
      .then((next) => {
        if (!cancelled) setSummary(next);
      })
      .catch((nextError: unknown) => {
        if (!cancelled) setError(nextError instanceof Error ? nextError.message : "Data portability probe failed");
      });
    return () => {
      cancelled = true;
    };
  }, [setActiveView]);

  const ok = passes(summary);

  return (
    <div
      data-verification-badge="T-31b"
      data-status={summary ? (ok ? "ok" : "error") : error ? "error" : "pending"}
      data-valid-zip={summary?.exportValidZip ?? false}
      data-manifest={summary?.manifestPresentCorrect ?? false}
      data-full-overwrite={summary?.fullOverwriteReplacesAllData ?? false}
      data-snapshot={summary?.snapshotBeforeFullOverwrite ?? false}
      data-snapshot-abort={summary?.forcedSnapshotFailureAbortsOverwrite ?? false}
      data-defaults={summary?.selectiveDefaultsSafe ?? false}
      data-choices={summary?.allSelectiveChoicesExecute ?? false}
      data-add-suffix={summary?.addSuffixesDuplicateIds ?? false}
      data-merge-conflict={summary?.mergeConflictReportGenerated ?? false}
      data-report={summary?.postImportReportAccurate ?? false}
      data-fresh-import={summary?.freshInstallImportWorks ?? false}
      data-dialog={summary?.saveOpenUsesTauriDialogPlugin ?? false}
      data-typed-rust={summary?.typedRustCommandsOnly ?? false}
      data-archive-io={summary?.archiveIoRustOwned ?? false}
      data-settings-dom={summary?.settingsDomConfirmed ?? false}
      data-defaults-dom={summary?.selectiveDefaultsRendered ?? false}
      className="fixed right-3 top-[2280px] z-[80] max-w-[980px] rounded-[8px] border border-[rgba(77,184,200,0.34)] bg-[rgba(8,18,24,0.88)] px-3 py-2 text-[10px] font-semibold text-[var(--text-secondary)] shadow-[0_10px_28px_rgba(0,0,0,0.35)] backdrop-blur-[16px]"
    >
      <span className={ok ? "text-[var(--status-green)]" : "text-[var(--status-red)]"}>Data Portability</span>
      <span className="ml-2">{ok ? "verified" : error ?? "checking"}</span>
    </div>
  );
}
