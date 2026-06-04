import { useState, useCallback, useEffect } from "react";
import {
  cancelSubscriptionDeviceFlow,
  disconnectSubscription,
  getSubscriptionStatus,
  listSubscriptionModels,
  startSubscriptionDeviceFlow,
  type ChatGptSubscriptionModel,
  type SubscriptionStatus,
} from "../ipc/subscription";

function errorMessage(error: unknown) {
  if (error instanceof Error) return error.message;
  if (typeof error === "object" && error && "message" in error) return String((error as { message?: unknown }).message);
  return "Subscription command failed.";
}

export function useSubscription() {
  const [status, setStatus] = useState<SubscriptionStatus | null>(null);
  const [models, setModels] = useState<ChatGptSubscriptionModel[]>([]);
  const [statusMessage, setStatusMessage] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);

  const refresh = useCallback(async () => {
    try {
      const s = await getSubscriptionStatus();
      setStatus(s);
      setError(null);
      return s;
    } catch (e) {
      return null;
    }
  }, []);

  const refreshModels = useCallback(async () => {
    try {
      const m = await listSubscriptionModels();
      setModels(m);
      setError(null);
      return m;
    } catch (e) {
      return [];
    }
  }, []);

  useEffect(() => {
    void refresh();
    void refreshModels();
  }, [refresh, refreshModels]);

  const startDeviceFlow = useCallback(async () => {
    try {
      const s = await startSubscriptionDeviceFlow();
      setStatus(s);
      setStatusMessage(s.pendingAuth ? "Device flow pending" : "Subscription updated");
      setError(null);
      void refreshModels();
      return s;
    } catch (e) {
      setError(errorMessage(e));
      throw e;
    }
  }, [refreshModels]);

  const cancelDeviceFlow = useCallback(async () => {
    try {
      const s = await cancelSubscriptionDeviceFlow();
      setStatus(s);
      setStatusMessage("Device flow canceled");
      setError(null);
      return s;
    } catch (e) {
      setError(errorMessage(e));
      throw e;
    }
  }, []);

  const disconnect = useCallback(async () => {
    try {
      const s = await disconnectSubscription();
      setStatus(s);
      setStatusMessage("Subscription disconnected");
      setError(null);
      return s;
    } catch (e) {
      setError(errorMessage(e));
      throw e;
    }
  }, []);

  return {
    status,
    models,
    statusMessage,
    error,
    refresh,
    refreshModels,
    startDeviceFlow,
    cancelDeviceFlow,
    disconnect,
  };
}
