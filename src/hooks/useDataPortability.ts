import { useState, useCallback } from "react";
import {
  dataPortabilityExport,
  dataPortabilityImport,
  dataPortabilitySelectiveDefaults,
  type DataExportRequest,
  type DataExportResult,
  type DataImportCategoryChoice,
  type DataImportCategoryOption,
  type DataImportReport,
} from "../ipc/dataPortability";
import { describeError } from "../lib/describeError";

function errorMessage(error: unknown) {
  return describeError(error);
}

function defaultsToChoices(options: DataImportCategoryOption[]) {
  return Object.fromEntries(options.map((option) => [option.category, option.defaultChoice]));
}

export function useDataPortability() {
  const [options, setOptions] = useState<DataImportCategoryOption[]>([]);
  const [selectedChoices, setSelectedChoices] = useState<Record<string, string>>({});
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [lastExport, setLastExport] = useState<DataExportResult | null>(null);
  const [lastImport, setLastImport] = useState<DataImportReport | null>(null);

  const refreshDefaults = useCallback(async () => {
    try {
      const opts = await dataPortabilitySelectiveDefaults();
      setOptions(opts);
      setSelectedChoices((prev) => (Object.keys(prev).length > 0 ? prev : defaultsToChoices(opts)));
      return opts;
    } catch (e) {
      return [];
    }
  }, []);

  const setChoice = useCallback((category: string, choice: string) => {
    setSelectedChoices((prev) => ({ ...prev, [category]: choice }));
  }, []);

  const exportData = useCallback(async (request: DataExportRequest = {}) => {
    setLoading(true);
    setError(null);
    try {
      const result = await dataPortabilityExport({ useDialog: true, ...request });
      setLastExport(result);
      setLoading(false);
      return result;
    } catch (e) {
      setError(errorMessage(e));
      setLoading(false);
      throw e;
    }
  }, []);

  const fullOverwriteImport = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const report = await dataPortabilityImport({
        mode: "fullOverwrite",
        confirmFullOverwrite: true,
        forceSnapshotFailure: false,
        useDialog: true,
      });
      setLastImport(report);
      setLoading(false);
      return report;
    } catch (e) {
      setError(errorMessage(e));
      setLoading(false);
      throw e;
    }
  }, []);

  const selectiveImport = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const opts = options.length > 0 ? options : await refreshDefaults();
      const choices: DataImportCategoryChoice[] = opts.map((option) => ({
        category: option.category,
        choice: (selectedChoices[option.category] ?? option.defaultChoice) as DataImportCategoryChoice["choice"],
      }));
      const report = await dataPortabilityImport({
        mode: "selective",
        choices,
        forceSnapshotFailure: false,
        useDialog: true,
      });
      setLastImport(report);
      setLoading(false);
      return report;
    } catch (e) {
      setError(errorMessage(e));
      setLoading(false);
      throw e;
    }
  }, [options, selectedChoices, refreshDefaults]);

  return {
    options,
    selectedChoices,
    loading,
    error,
    lastExport,
    lastImport,
    refreshDefaults,
    setChoice,
    exportData,
    fullOverwriteImport,
    selectiveImport,
  };
}
