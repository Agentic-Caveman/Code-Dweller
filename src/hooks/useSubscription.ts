import { useEffect } from "react";
import { useSubscriptionStore } from "../stores/subscriptionStore";

// Guards the one-time initial fetch so the many components that read
// subscription state (every Frontier provider card + the panel) share a single
// status/model load instead of each firing their own keyring + file reads.
let initialFetchStarted = false;
const providerFetchStarted: Record<string, boolean> = {};
const EMPTY_SUBSCRIPTION_MODELS: [] = [];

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
    void refresh({ providerId });
    void refreshModels({ providerId });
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
