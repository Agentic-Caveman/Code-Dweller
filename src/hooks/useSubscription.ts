import { useEffect } from "react";
import { useSubscriptionStore } from "../stores/subscriptionStore";

// Guards the one-time initial fetch so the many components that read
// subscription state (every Frontier provider card + the panel) share a single
// status/model load instead of each firing their own keyring + file reads.
let initialFetchStarted = false;

export function useSubscription() {
  const status = useSubscriptionStore((state) => state.status);
  const models = useSubscriptionStore((state) => state.models);
  const statusMessage = useSubscriptionStore((state) => state.statusMessage);
  const error = useSubscriptionStore((state) => state.error);
  const refresh = useSubscriptionStore((state) => state.refresh);
  const refreshModels = useSubscriptionStore((state) => state.refreshModels);
  const startDeviceFlow = useSubscriptionStore((state) => state.startDeviceFlow);
  const cancelDeviceFlow = useSubscriptionStore((state) => state.cancelDeviceFlow);
  const disconnect = useSubscriptionStore((state) => state.disconnect);

  useEffect(() => {
    if (initialFetchStarted) return;
    initialFetchStarted = true;
    void refresh();
    void refreshModels();
  }, [refresh, refreshModels]);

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
