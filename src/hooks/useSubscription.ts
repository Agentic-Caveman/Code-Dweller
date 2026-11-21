import { useEffect } from "react";
import { useSubscriptionStore } from "../stores/subscriptionStore";

// Guards the one-time initial fetch so the many components that read
// subscription state (every Frontier provider card + the panel) share a single
// status/model load instead of each firing their own keyring + file reads.
let initialFetchStarted = false;
const providerFetchStarted: Record<string, boolean> = {};
const EMPTY_SUBSCRIPTION_MODELS: [] = [];

/** Disconnected or reauthorization-required subscriptions have no live catalog. */
export function shouldRefreshSubscriptionCatalog(status: {
  connected: boolean;
  pendingAuth: boolean;
  needsReauth: boolean;
} | null): boolean {
  return Boolean(status?.connected && !status.pendingAuth && !status.needsReauth);
}

export function useSubscription(providerId = "chatgpt") {
  const status = useSubscriptionStore((state) => state.statusesByProvider[providerId] ?? (providerId === "chatgpt" ? state.status : null));
  const models = useSubscriptionStore((state) => state.modelsByProvider[providerId] ?? (providerId === "chatgpt" ? state.models : EMPTY_SUBSCRIPTION_MODELS));
  const statusMessage = useSubscriptionStore((state) => state.statusMessage);
  const error = useSubscriptionStore((state) => state.error);
  const refresh = useSubscriptionStore((state) => state.refresh);
  const refreshModels = useSubscriptionStore((state) => state.refreshModels);
  const startDeviceFlow = useSubscriptionStore((state) => state.startDeviceFlow);
  const cancelDeviceFlow = useSubscriptionStore((state) => state.cancelDeviceFlow);
  const completeManualCode = useSubscriptionStore((state) => state.completeManualCode);
  const disconnect = useSubscriptionStore((state) => state.disconnect);

  useEffect(() => {
    if (providerId === "chatgpt") {
      if (initialFetchStarted) return;
      initialFetchStarted = true;
    } else {
      if (providerFetchStarted[providerId]) return;
      providerFetchStarted[providerId] = true;
    }
    void refresh({ providerId }).then((current) => {
      if (shouldRefreshSubscriptionCatalog(current)) {
        return refreshModels({ providerId });
      }
    }).catch(() => undefined);
  }, [providerId, refresh, refreshModels]);

  return {
    status,
    models,
    statusMessage,
    error,
    refresh,
    refreshModels,
    startDeviceFlow: () => startDeviceFlow(providerId),
    cancelDeviceFlow: () => cancelDeviceFlow(providerId),
    completeManualCode: (code: string, manualExchange?: import("../ipc/subscription").ManualCodeExchange | null) => completeManualCode(providerId, code, manualExchange),
    disconnect: () => disconnect(providerId),
  };
}
