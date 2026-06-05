import { invoke } from "../diagnostics/transitionInstrumentation";

export const SUBSCRIPTION_COMMANDS = {
  getStatus: "subscription_get_status",
  listModels: "subscription_list_models",
  startDeviceFlow: "subscription_start_device_flow",
  cancelDeviceFlow: "subscription_cancel_device_flow",
  disconnect: "subscription_disconnect",
  runProbe: "subscription_run_probe",
} as const;

export interface ChatGptSubscriptionModel {
  id: string;
  label: string;
  context_window: number;
}

export interface SubscriptionPendingStatus {
  userCode: string;
  verificationUri: string;
  verificationUriComplete: string;
  expiresAt: string;
}

export interface SubscriptionStatus {
  chunk: "T-19";
  dataRoot: string;
  connected: boolean;
  pendingAuth: boolean;
  needsReauth: boolean;
  lastError?: string | null;
  persistenceDegraded: boolean;
  accessTokenCached: boolean;
  pending?: SubscriptionPendingStatus | null;
  configSource: string;
  responsesEndpoint?: string | null;
  defaultModel?: string | null;
  modelCount: number;
  timestamp: string;
}

export interface SubscriptionProbeSummary {
  chunk: "T-19";
  dataRoot: string;
  deviceFlowConfigValid: boolean;
  oauthConfigCacheReadable: boolean;
  bundledFallbackReadable: boolean;
  responsesEndpointConfigured: boolean;
  refreshTokenUsesKeyring: boolean;
  refreshTokenNeverWrittenToDisk: boolean;
  refreshTokenNeverReturnedToRenderer: boolean;
  namespaceEnforced: boolean;
  reauthFlowSetsStatus: boolean;
  reauthEventEmitted: boolean;
  statusCommandHidesTokens: boolean;
  browserDomConfirmed: boolean;
  configSource: string;
  timestamp: string;
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

async function fetchDevSubscriptionJson<T>(path: string, init?: RequestInit): Promise<T> {
  const response = await fetch(path, { cache: "no-store", ...init });
  if (!response.ok) throw new Error(`Subscription fallback unavailable: ${path}`);
  return response.json() as Promise<T>;
}

export async function getSubscriptionStatus(): Promise<SubscriptionStatus> {
  try {
    return await invoke<SubscriptionStatus>(SUBSCRIPTION_COMMANDS.getStatus);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevSubscriptionJson<SubscriptionStatus>("/__codedweller/subscription-status");
  }
}

export async function listSubscriptionModels(): Promise<ChatGptSubscriptionModel[]> {
  try {
    return await invoke<ChatGptSubscriptionModel[]>(SUBSCRIPTION_COMMANDS.listModels);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevSubscriptionJson<ChatGptSubscriptionModel[]>("/__codedweller/subscription-models");
  }
}

export async function startSubscriptionDeviceFlow(): Promise<SubscriptionStatus> {
  try {
    return await invoke<SubscriptionStatus>(SUBSCRIPTION_COMMANDS.startDeviceFlow);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevSubscriptionJson<SubscriptionStatus>("/__codedweller/subscription-start-device-flow", {
      method: "POST",
    });
  }
}

export async function cancelSubscriptionDeviceFlow(): Promise<SubscriptionStatus> {
  try {
    return await invoke<SubscriptionStatus>(SUBSCRIPTION_COMMANDS.cancelDeviceFlow);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevSubscriptionJson<SubscriptionStatus>("/__codedweller/subscription-cancel-device-flow", {
      method: "POST",
    });
  }
}

export async function disconnectSubscription(): Promise<SubscriptionStatus> {
  try {
    return await invoke<SubscriptionStatus>(SUBSCRIPTION_COMMANDS.disconnect);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevSubscriptionJson<SubscriptionStatus>("/__codedweller/subscription-disconnect", {
      method: "POST",
    });
  }
}

export async function runSubscriptionProbe(): Promise<SubscriptionProbeSummary> {
  try {
    return await invoke<SubscriptionProbeSummary>(SUBSCRIPTION_COMMANDS.runProbe);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevSubscriptionJson<SubscriptionProbeSummary>("/__codedweller/subscription-verification-state");
  }
}
