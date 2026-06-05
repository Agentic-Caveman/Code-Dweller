import { invoke } from "../diagnostics/transitionInstrumentation";

export const DATA_PORTABILITY_COMMANDS = {
  exportData: "data_portability_export",
  importData: "data_portability_import",
  selectiveDefaults: "data_portability_selective_defaults",
  runProbe: "data_portability_run_probe",
} as const;

export type ImportChoice = "overwrite" | "merge" | "add" | "skip";
export type ImportMode = "fullOverwrite" | "selective";

export interface DataExportRequest {
  targetPath?: string | null;
  useDialog?: boolean | null;
}

export interface DataImportCategoryChoice {
  category: string;
  choice: ImportChoice;
}

export interface DataImportRequest {
  archivePath?: string | null;
  mode: ImportMode;
  confirmFullOverwrite?: boolean | null;
  choices?: DataImportCategoryChoice[] | null;
  forceSnapshotFailure?: boolean | null;
  useDialog?: boolean | null;
}

export interface DataImportCategoryOption {
  category: string;
  label: string;
  choices: ImportChoice[];
  defaultChoice: ImportChoice;
}

export interface DataExportManifestCategory {
  id: string;
  label: string;
  fileCount: number;
}

export interface DataExportManifest {
  version: number;
  exportDate: string;
  codeDwellerVersion: string;
  categories: DataExportManifestCategory[];
}

export interface DataExportResult {
  archivePath: string;
  manifest: DataExportManifest;
  entryCount: number;
  bytesWritten: number;
  usedDialog: boolean;
  typedRustCommandsOnly: boolean;
  archiveIoRustOwned: boolean;
}

export interface ImportConflict {
  category: string;
  path: string;
  existing: string;
  incoming: string;
  resolution: string;
}

export interface CategoryImportReport {
  category: string;
  choice: ImportChoice;
  importedFiles: number;
  skippedFiles: number;
  conflicts: ImportConflict[];
}

export interface DataImportReport {
  mode: ImportMode;
  archivePath: string;
  snapshotId?: string | null;
  usedDialog: boolean;
  categories: CategoryImportReport[];
  importedCount: number;
  skippedCount: number;
  conflictCount: number;
  postImportReportAccurate: boolean;
}

export interface DataPortabilityProbeSummary {
  chunk: "T-31b";
  dataRoot: string;
  exportValidZip: boolean;
  archiveContainsAllCategories: boolean;
  manifestPresentCorrect: boolean;
  fullOverwriteReplacesAllData: boolean;
  snapshotBeforeFullOverwrite: boolean;
  forcedSnapshotFailureAbortsOverwrite: boolean;
  selectiveDefaultsSafe: boolean;
  allSelectiveChoicesExecute: boolean;
  addSuffixesDuplicateIds: boolean;
  mergeConflictReportGenerated: boolean;
  postImportReportAccurate: boolean;
  freshInstallImportWorks: boolean;
  saveOpenUsesTauriDialogPlugin: boolean;
  typedRustCommandsOnly: boolean;
  archiveIoRustOwned: boolean;
  archivePath: string;
  timestamp: string;
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

async function fetchDevPortabilityJson<T>(path: string, init?: RequestInit): Promise<T> {
  const response = await fetch(path, {
    cache: "no-store",
    ...init,
    headers: {
      ...(init?.body ? { "content-type": "application/json" } : {}),
      ...init?.headers,
    },
  });
  if (!response.ok) throw new Error(`Data portability fallback unavailable: ${path}`);
  return response.json() as Promise<T>;
}

export async function dataPortabilitySelectiveDefaults(): Promise<DataImportCategoryOption[]> {
  try {
    return await invoke<DataImportCategoryOption[]>(DATA_PORTABILITY_COMMANDS.selectiveDefaults);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevPortabilityJson<DataImportCategoryOption[]>("/__codedweller/data-portability/defaults");
  }
}

export async function dataPortabilityExport(request: DataExportRequest = {}): Promise<DataExportResult> {
  try {
    return await invoke<DataExportResult>(DATA_PORTABILITY_COMMANDS.exportData, { request });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevPortabilityJson<DataExportResult>("/__codedweller/data-portability/export", {
      method: "POST",
      body: JSON.stringify(request),
    });
  }
}

export async function dataPortabilityImport(request: DataImportRequest): Promise<DataImportReport> {
  try {
    return await invoke<DataImportReport>(DATA_PORTABILITY_COMMANDS.importData, { request });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevPortabilityJson<DataImportReport>("/__codedweller/data-portability/import", {
      method: "POST",
      body: JSON.stringify(request),
    });
  }
}

export async function dataPortabilityRunProbe(): Promise<DataPortabilityProbeSummary> {
  try {
    return await invoke<DataPortabilityProbeSummary>(DATA_PORTABILITY_COMMANDS.runProbe);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevPortabilityJson<DataPortabilityProbeSummary>("/__codedweller/data-portability/verification");
  }
}
