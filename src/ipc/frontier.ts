import { invoke } from "../diagnostics/transitionInstrumentation";

export const FRONTIER_COMMANDS = {
  listProviders: "frontier_list_providers",
  connectProvider: "frontier_connect_provider",
  disconnectProvider: "frontier_disconnect_provider",
  setProviderEnabled: "frontier_set_provider_enabled",
  refreshProviderModels: "frontier_refresh_provider_models",
  listModelEndpoints: "frontier_list_model_endpoints",
  setModelRouting: "frontier_set_model_routing",
} as const;

export type FrontierProviderId = "openai" | "chatgpt" | "xai" | "claude-subscription" | "anthropic" | "google" | "openrouter";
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
  /** Reasoning-effort levels the provider's catalog says this model accepts
   *  (OpenRouter `reasoning.supported_efforts`). Absent = unknown; the
   *  composer picker filters to this set when present. */
  supportedReasoningEfforts?: string[] | null;
  /** Unix seconds: the date the lab released this model. Absent = not in the
   *  declared table, which sorts after every dated model. */
  declaredReleaseAt?: number | null;
  /** Unix seconds: when this provider began listing the model. OpenRouter is
   *  the only one that reports it, and it is what OpenRouter's list sorts by —
   *  it maintains itself as OpenRouter adds and drops models. */
  hostedAt?: number | null;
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
  modelsFetchedAt?: string | null;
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

/** One upstream host serving a model. A model on OpenRouter is typically
 *  served by many companies at different prices, quantizations and context
 *  ceilings, and a prompt cache belongs to whichever one wrote it. */
export interface FrontierModelEndpoint {
  /** Routing slug (`z-ai/fp8`, `cloudflare`) — the value the gateway accepts
   *  in a routing preference. The display name is not accepted there. */
  tag: string;
  providerName: string;
  contextLength?: number | null;
  maxCompletionTokens?: number | null;
  quantization?: string | null;
  inputPerMillion?: number | null;
  cachedInputPerMillion?: number | null;
  outputPerMillion?: number | null;
  /** Fraction off list when the host is running a promotion (0.5 = half
   *  price). The prices above are already discounted. */
  discount?: number | null;
  uptimeLast30m?: number | null;
  supportsImplicitCaching?: boolean | null;
}

export interface FrontierModelRouting {
  endpoints: FrontierModelEndpoint[];
  /** Saved routing slugs, most preferred first. Empty = no preference. */
  order: string[];
  allowFallbacks: boolean;
}

/** The hosts serving one model, plus the ranking saved for it. Fetched when a
 *  model is selected — there is no bulk form of this listing, and a user
 *  routes to a handful of models rather than the whole catalog. */
export async function listFrontierModelEndpoints(
  provider: FrontierProviderId,
  modelId: string,
): Promise<FrontierModelRouting> {
  try {
    return await invoke<FrontierModelRouting>(FRONTIER_COMMANDS.listModelEndpoints, { provider, modelId });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevFrontierJson<FrontierModelRouting>("/__codedweller/frontier-model-endpoints", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ provider, modelId }),
    });
  }
}

/** Save (or, with an empty `order`, clear) the ranked host preference. */
export async function setFrontierModelRouting(
  provider: FrontierProviderId,
  modelId: string,
  order: string[],
  allowFallbacks: boolean,
): Promise<FrontierModelRouting> {
  try {
    return await invoke<FrontierModelRouting>(FRONTIER_COMMANDS.setModelRouting, {
      provider,
      modelId,
      order,
      allowFallbacks,
    });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevFrontierJson<FrontierModelRouting>("/__codedweller/frontier-model-routing", {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ provider, modelId, order, allowFallbacks }),
    });
  }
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
