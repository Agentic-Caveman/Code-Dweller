import { invoke } from "../diagnostics/transitionInstrumentation";

export const FRONTIER_COMMANDS = {
  listProviders: "frontier_list_providers",
  connectProvider: "frontier_connect_provider",
  disconnectProvider: "frontier_disconnect_provider",
  setProviderEnabled: "frontier_set_provider_enabled",
  refreshProviderModels: "frontier_refresh_provider_models",
} as const;

export type FrontierProviderId = "openai" | "chatgpt" | "xai" | "anthropic" | "google" | "openrouter";
export type FrontierProviderKind = "api-key" | "subscription";

export interface FrontierPrice {
  inputPerMillion: number;
  cachedInputPerMillion?: number | null;
  outputPerMillion: number;
  pricingSource: string;
  pricingFetchedAt: string;
  pricingVerified: boolean;
  pricingProvider: string;
}

export interface FrontierModel {
  id: string;
  name: string;
  provider: FrontierProviderId;
  contextWindow: number;
  pricing?: FrontierPrice;
}

export interface FrontierProviderCard {
  id: FrontierProviderId;
  label: string;
  description: string;
  kind: FrontierProviderKind;
  enabled: boolean;
  connected: boolean;
  account?: string | null;
  models: FrontierModel[];
  modelCount: number;
  error?: string | null;
}

export interface FrontierProviderList {
  chunk: "T-18";
  dataRoot: string;
  providers: FrontierProviderCard[];
  oauthConfigSource: string;
  timestamp: string;
}

export interface FrontierConnectRequest {
  provider: FrontierProviderId;
  apiKey: string;
}



function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

async function fetchDevFrontierJson<T>(path: string, init?: RequestInit): Promise<T> {
  const response = await fetch(path, { cache: "no-store", ...init });
  if (!response.ok) throw new Error(`Frontier fallback unavailable: ${path}`);
  return response.json() as Promise<T>;
}

export async function listFrontierProviders(): Promise<FrontierProviderList> {
  try {
    return await invoke<FrontierProviderList>(FRONTIER_COMMANDS.listProviders);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevFrontierJson<FrontierProviderList>("/__codedweller/frontier-state");
  }
}

export async function connectFrontierProvider(request: FrontierConnectRequest): Promise<FrontierProviderCard> {
  try {
    return await invoke<FrontierProviderCard>(FRONTIER_COMMANDS.connectProvider, { request });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevFrontierJson<FrontierProviderCard>("/__codedweller/frontier-connect", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify(request),
    });
  }
}

export async function disconnectFrontierProvider(provider: FrontierProviderId): Promise<FrontierProviderCard> {
  try {
    return await invoke<FrontierProviderCard>(FRONTIER_COMMANDS.disconnectProvider, { provider });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevFrontierJson<FrontierProviderCard>("/__codedweller/frontier-disconnect", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ provider }),
    });
  }
}

// Re-fetch a connected API-key provider's live model list, replacing the
// connect-time cache.
export async function refreshFrontierProviderModels(provider: FrontierProviderId): Promise<FrontierProviderCard> {
  try {
    return await invoke<FrontierProviderCard>(FRONTIER_COMMANDS.refreshProviderModels, { provider });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevFrontierJson<FrontierProviderCard>("/__codedweller/frontier-refresh-models", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ provider }),
    });
  }
}

export async function setFrontierProviderEnabled(provider: FrontierProviderId, enabled: boolean): Promise<FrontierProviderCard> {
  try {
    return await invoke<FrontierProviderCard>(FRONTIER_COMMANDS.setProviderEnabled, { provider, enabled });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevFrontierJson<FrontierProviderCard>("/__codedweller/frontier-provider-enabled", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ provider, enabled }),
    });
  }
}
