import { invoke } from "../diagnostics/transitionInstrumentation";

export const FRONTIER_COMMANDS = {
  listProviders: "frontier_list_providers",
  connectProvider: "frontier_connect_provider",
  disconnectProvider: "frontier_disconnect_provider",
  setProviderEnabled: "frontier_set_provider_enabled",
  runProbe: "frontier_run_probe",
} as const;

export type FrontierProviderId = "openai" | "chatgpt" | "anthropic" | "google" | "openrouter";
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

export interface FrontierProviderProbeSummary {
  chunk: "T-18";
  dataRoot: string;
  providerCardsSeparate: boolean;
  cardCount: number;
  apiKeyProviderCount: number;
  subscriptionCardPresent: boolean;
  featureFlagsPerCard: boolean;
  apiKeyProvidersUseKeyring: boolean;
  keyringRoundTripFailures: string[];
  workerKeyringRoundTrip: boolean;
  namespaceEnforced: boolean;
  apiKeysNeverWrittenToDisk: boolean;
  apiKeysNeverReturnedToRenderer: boolean;
  oauthConfigLoaded: boolean;
  bundledOauthFallbackLoaded: boolean;
  probeCredentialsCleanedUp: boolean;
  browserDomConfirmed: boolean;
  oauthConfigSource: string;
  timestamp: string;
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

export async function runFrontierProviderProbe(): Promise<FrontierProviderProbeSummary> {
  try {
    return await invoke<FrontierProviderProbeSummary>(FRONTIER_COMMANDS.runProbe);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevFrontierJson<FrontierProviderProbeSummary>("/__codedweller/frontier-verification-state");
  }
}
