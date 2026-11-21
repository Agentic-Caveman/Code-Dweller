import { invoke } from "../diagnostics/transitionInstrumentation";
import type { IpcReasoningCapability } from "../lib/reasoningEfforts";

export const SUBSCRIPTION_COMMANDS = {
  getStatus: "subscription_get_status",
  listModels: "subscription_list_models",
  startDeviceFlow: "subscription_start_device_flow",
  cancelDeviceFlow: "subscription_cancel_device_flow",
  completeManualCode: "subscription_complete_manual_code",
  disconnect: "subscription_disconnect",
} as const;

export interface SubscriptionModel {
  id: string;
  label: string;
  context_window: number;
  max_context_window?: number | null;
  effective_context_window?: number | null;
  max_output_tokens?: number | null;
  supported_reasoning_efforts?: string[] | null;
  default_reasoning_effort?: string | null;
  /** §2 ReasoningCapability for this (provider, model, route). Subscription
   *  rows are snake_case end to end, but both casings are accepted until the
   *  backend producer's casing is confirmed (see normalizeIpcReasoningCapability). */
  reasoning_capability?: IpcReasoningCapability | null;
  reasoningCapability?: IpcReasoningCapability | null;
  /** Declared release date; what actually orders the subscription lists,
   *  since those catalogs send no date of their own. */
  declared_release_at?: number | null;
  /** The account catalog advertises a fast speed tier for this model. */
  supports_fast?: boolean;
  /** Promotion in Cline's free feed; distinct from the paid Pass route. */
  is_free?: boolean;
}

export interface SubscriptionPendingStatus {
  userCode: string;
  verificationUri: string;
  verificationUriComplete: string;
  expiresAt: string;
  manualExchange?: ManualCodeExchange | null;
}

export interface ManualCodeExchange {
  tokenEndpoint: string;
  redirectUri: string;
  codeVerifier: string;
}

export interface SubscriptionStatus {
  chunk: "T-19";
  dataRoot: string;
  providerId: string;
  providerLabel: string;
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

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

async function fetchDevSubscriptionJson<T>(path: string, init?: RequestInit): Promise<T> {
  const response = await fetch(path, { cache: "no-store", ...init });
  if (!response.ok) throw new Error(`Subscription fallback unavailable: ${path}`);
  return response.json() as Promise<T>;
}

export async function getSubscriptionStatus(providerId = "chatgpt"): Promise<SubscriptionStatus> {
  try {
    return await invoke<SubscriptionStatus>(SUBSCRIPTION_COMMANDS.getStatus, { providerId });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevSubscriptionJson<SubscriptionStatus>("/__codedweller/subscription-status");
  }
}

export async function listSubscriptionModels(providerId = "chatgpt", force = false): Promise<SubscriptionModel[]> {
  try {
    return await invoke<SubscriptionModel[]>(SUBSCRIPTION_COMMANDS.listModels, { providerId, force });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevSubscriptionJson<SubscriptionModel[]>(
      `/__codedweller/subscription-models?providerId=${encodeURIComponent(providerId)}`,
    );
  }
}

export async function startSubscriptionDeviceFlow(providerId = "chatgpt"): Promise<SubscriptionStatus> {
  try {
    return await invoke<SubscriptionStatus>(SUBSCRIPTION_COMMANDS.startDeviceFlow, { providerId });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevSubscriptionJson<SubscriptionStatus>("/__codedweller/subscription-start-device-flow", {
      method: "POST",
    });
  }
}

export async function cancelSubscriptionDeviceFlow(providerId = "chatgpt"): Promise<SubscriptionStatus> {
  try {
    return await invoke<SubscriptionStatus>(SUBSCRIPTION_COMMANDS.cancelDeviceFlow, { providerId });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevSubscriptionJson<SubscriptionStatus>("/__codedweller/subscription-cancel-device-flow", {
      method: "POST",
    });
  }
}

export async function completeSubscriptionManualCode(providerId = "chatgpt", code: string, manualExchange?: ManualCodeExchange | null): Promise<SubscriptionStatus> {
  try {
    return await invoke<SubscriptionStatus>(SUBSCRIPTION_COMMANDS.completeManualCode, { providerId, code, manualExchange });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevSubscriptionJson<SubscriptionStatus>("/__codedweller/subscription-complete-manual-code", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ providerId, code, manualExchange }),
    });
  }
}

export async function disconnectSubscription(providerId = "chatgpt"): Promise<SubscriptionStatus> {
  try {
    return await invoke<SubscriptionStatus>(SUBSCRIPTION_COMMANDS.disconnect, { providerId });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevSubscriptionJson<SubscriptionStatus>("/__codedweller/subscription-disconnect", {
      method: "POST",
    });
  }
}
