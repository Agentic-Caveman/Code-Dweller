import { create } from "zustand";
import {
  dataPortabilityExport,
  dataPortabilityImport,
  dataPortabilityRunProbe,
  dataPortabilitySelectiveDefaults,
  type DataExportRequest,
  type DataExportResult,
  type DataImportCategoryChoice,
  type DataImportCategoryOption,
  type DataImportReport,
  type DataPortabilityProbeSummary,
} from "../ipc/dataPortability";

interface DataPortabilityStore {
  options: DataImportCategoryOption[];
  selectedChoices: Record<string, string>;
  loading: boolean;
  error: string | null;
  lastExport: DataExportResult | null;
  lastImport: DataImportReport | null;
  refreshDefaults: () => Promise<DataImportCategoryOption[]>;
  setChoice: (category: string, choice: string) => void;
  exportData: (request?: DataExportRequest) => Promise<DataExportResult>;
  fullOverwriteImport: () => Promise<DataImportReport>;
  selectiveImport: () => Promise<DataImportReport>;
  runVerificationProbe: () => Promise<DataPortabilityProbeSummary>;
}

function errorMessage(error: unknown) {
  return error instanceof Error ? error.message : String(error);
}

function defaultsToChoices(options: DataImportCategoryOption[]) {
  return Object.fromEntries(options.map((option) => [option.category, option.defaultChoice]));
}

export const useDataPortabilityStore = create<DataPortabilityStore>((set, get) => ({
  options: [],
  selectedChoices: {},
  loading: false,
  error: null,
  lastExport: null,
  lastImport: null,

  refreshDefaults: async () => {
    const options = await dataPortabilitySelectiveDefaults();
    set((state) => ({
      options,
      selectedChoices: Object.keys(state.selectedChoices).length > 0 ? state.selectedChoices : defaultsToChoices(options),
    }));
    return options;
  },

  setChoice: (category: string, choice: string) => {
    set((state) => ({ selectedChoices: { ...state.selectedChoices, [category]: choice } }));
  },

  exportData: async (request = {}) => {
    set({ loading: true, error: null });
    try {
      const result = await dataPortabilityExport({ useDialog: true, ...request });
      set({ lastExport: result, loading: false });
      return result;
    } catch (error) {
      set({ error: errorMessage(error), loading: false });
      throw error;
    }
  },

  fullOverwriteImport: async () => {
    set({ loading: true, error: null });
    try {
      const report = await dataPortabilityImport({
        mode: "fullOverwrite",
        confirmFullOverwrite: true,
        forceSnapshotFailure: false,
        useDialog: true,
      });
      set({ lastImport: report, loading: false });
      return report;
    } catch (error) {
      set({ error: errorMessage(error), loading: false });
      throw error;
    }
  },

  selectiveImport: async () => {
    set({ loading: true, error: null });
    try {
      const options = get().options.length > 0 ? get().options : await get().refreshDefaults();
      const selected = get().selectedChoices;
      const choices: DataImportCategoryChoice[] = options.map((option) => ({
        category: option.category,
        choice: (selected[option.category] ?? option.defaultChoice) as DataImportCategoryChoice["choice"],
      }));
      const report = await dataPortabilityImport({
        mode: "selective",
        choices,
        forceSnapshotFailure: false,
        useDialog: true,
      });
      set({ lastImport: report, loading: false });
      return report;
    } catch (error) {
      set({ error: errorMessage(error), loading: false });
      throw error;
    }
  },

  runVerificationProbe: async () => {
    const summary = await dataPortabilityRunProbe();
    await get().refreshDefaults().catch(() => undefined);
    return summary;
  },
}));
