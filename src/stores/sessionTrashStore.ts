import { create } from "zustand";
import {
  emptySessionTrash,
  getSessionTrashSettings,
  listTrashedSessions,
  permanentlyDeleteTrashedSession,
  restoreTrashedSession,
  runSessionTrashAutoPurge,
  runSessionTrashProbe,
  setSessionTrashSettings,
  type AutoPurgeSessionTrashResult,
  type EmptySessionTrashResult,
  type PermanentDeleteSessionResult,
  type RestoreTrashSessionResult,
  type SessionTrashProbeSummary,
  type SessionTrashSettings,
  type TrashSessionMetadata,
} from "../ipc/sessions";
import { useChatStore } from "./chatStore";

interface SessionTrashStore {
  trashedSessions: TrashSessionMetadata[];
  settings: SessionTrashSettings;
  loading: boolean;
  error: string | null;
  lastResult: string | null;
  refresh: () => Promise<TrashSessionMetadata[]>;
  refreshSettings: () => Promise<SessionTrashSettings>;
  restore: (trashId: string) => Promise<RestoreTrashSessionResult>;
  permanentlyDelete: (trashId: string) => Promise<PermanentDeleteSessionResult>;
  emptyTrash: () => Promise<EmptySessionTrashResult>;
  setAutoPurge: (enabled: boolean, days: 7 | 30 | 90) => Promise<SessionTrashSettings>;
  runAutoPurge: () => Promise<AutoPurgeSessionTrashResult>;
  runVerificationProbe: () => Promise<SessionTrashProbeSummary>;
}

const defaultSettings: SessionTrashSettings = {
  autoPurgeEnabled: false,
  autoPurgeDays: 30,
};

function errorMessage(error: unknown) {
  return error instanceof Error ? error.message : String(error);
}

export const useSessionTrashStore = create<SessionTrashStore>((set, get) => ({
  trashedSessions: [],
  settings: defaultSettings,
  loading: false,
  error: null,
  lastResult: null,

  refresh: async () => {
    set({ loading: true, error: null });
    try {
      const trashedSessions = await listTrashedSessions();
      set({ trashedSessions, loading: false });
      return trashedSessions;
    } catch (error) {
      set({ error: errorMessage(error), loading: false });
      throw error;
    }
  },

  refreshSettings: async () => {
    try {
      const settings = await getSessionTrashSettings();
      set({ settings });
      return settings;
    } catch (error) {
      set({ error: errorMessage(error) });
      throw error;
    }
  },

  restore: async (trashId: string) => {
    const result = await restoreTrashedSession(trashId);
    set({ lastResult: `Restored ${result.sessionId}`, error: null });
    await get().refresh();
    useChatStore.setState((state) => ({
      sessionListRefreshToken: state.sessionListRefreshToken + 1,
    }));
    return result;
  },

  permanentlyDelete: async (trashId: string) => {
    const result = await permanentlyDeleteTrashedSession(trashId);
    set({ lastResult: result.deleted ? `Deleted ${trashId}` : `Missing ${trashId}`, error: null });
    await get().refresh();
    return result;
  },

  emptyTrash: async () => {
    const result = await emptySessionTrash(true);
    set({ lastResult: `Emptied ${result.deletedCount} trashed sessions`, error: null });
    await get().refresh();
    return result;
  },

  setAutoPurge: async (enabled: boolean, days: 7 | 30 | 90) => {
    const settings = await setSessionTrashSettings(enabled, days);
    set({ settings, lastResult: settings.autoPurgeEnabled ? `Auto-purge ${settings.autoPurgeDays} days` : "Auto-purge off" });
    return settings;
  },

  runAutoPurge: async () => {
    const result = await runSessionTrashAutoPurge();
    set({ lastResult: `Auto-purged ${result.purgedCount} sessions`, settings: result.settings });
    await get().refresh();
    return result;
  },

  runVerificationProbe: async () => {
    const summary = await runSessionTrashProbe();
    await get().refresh().catch(() => undefined);
    await get().refreshSettings().catch(() => undefined);
    return summary;
  },
}));
