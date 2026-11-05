import { useState, useCallback, useEffect } from "react";
import {
  emptySessionTrash,
  getSessionTrashSettings,
  listTrashedSessions,
  permanentlyDeleteTrashedSession,
  restoreTrashedSession,
  runSessionTrashAutoPurge,
  setSessionTrashSettings,
  type SessionTrashSettings,
  type TrashSessionMetadata,
} from "../ipc/sessions";
import { invalidateSessionCatalog } from "../stores/sessionCatalog";
import { describeError } from "../lib/describeError";

const defaultSettings: SessionTrashSettings = {
  autoPurgeEnabled: false,
  autoPurgeDays: 30,
};

function errorMessage(error: unknown) {
  return describeError(error);
}

export function useSessionTrash() {
  const [trashedSessions, setTrashedSessions] = useState<TrashSessionMetadata[]>([]);
  const [settings, setSettings] = useState<SessionTrashSettings>(defaultSettings);
  const [loading, setLoading] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [lastResult, setLastResult] = useState<string | null>(null);

  const refresh = useCallback(async () => {
    setLoading(true);
    setError(null);
    try {
      const sessions = await listTrashedSessions();
      setTrashedSessions(sessions);
      setLoading(false);
      return sessions;
    } catch (e) {
      setError(errorMessage(e));
      setLoading(false);
      throw e;
    }
  }, []);

  const refreshSettings = useCallback(async () => {
    try {
      const s = await getSessionTrashSettings();
      setSettings(s);
      return s;
    } catch (e) {
      setError(errorMessage(e));
      throw e;
    }
  }, []);

  useEffect(() => {
    void refresh();
    void refreshSettings();
  }, [refresh, refreshSettings]);

  const restore = useCallback(async (trashId: string) => {
    const result = await restoreTrashedSession(trashId);
    setLastResult(`Restored ${result.sessionId}`);
    setError(null);
    await refresh();
    invalidateSessionCatalog();
    return result;
  }, [refresh]);

  const permanentlyDelete = useCallback(async (trashId: string) => {
    const result = await permanentlyDeleteTrashedSession(trashId);
    setLastResult(result.deleted ? `Deleted ${trashId}` : `Missing ${trashId}`);
    setError(null);
    await refresh();
    return result;
  }, [refresh]);

  const emptyTrash = useCallback(async () => {
    try {
      const result = await emptySessionTrash(true);
      setLastResult(`Emptied ${result.deletedCount} trashed sessions`);
      setError(null);
      await refresh();
      return result;
    } catch (e) {
      const message = errorMessage(e);
      try {
        await refresh();
      } catch {
        // Preserve the deletion error; it is the actionable failure here.
      }
      setError(message);
      throw e;
    }
  }, [refresh]);

  const setAutoPurge = useCallback(async (enabled: boolean, days: 7 | 30 | 90) => {
    const s = await setSessionTrashSettings(enabled, days);
    setSettings(s);
    setLastResult(s.autoPurgeEnabled ? `Auto-purge ${s.autoPurgeDays} days` : "Auto-purge off");
    invalidateSessionCatalog();
    return s;
  }, []);

  const runAutoPurge = useCallback(async () => {
    const result = await runSessionTrashAutoPurge();
    setLastResult(`Auto-purged ${result.purgedCount} sessions`);
    setSettings(result.settings);
    await refresh();
    return result;
  }, [refresh]);

  return {
    trashedSessions,
    settings,
    loading,
    error,
    lastResult,
    refresh,
    refreshSettings,
    restore,
    permanentlyDelete,
    emptyTrash,
    setAutoPurge,
    runAutoPurge,
  };
}
