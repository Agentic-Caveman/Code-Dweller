import { invoke } from "../diagnostics/transitionInstrumentation";
import type { IpcReasoningCapability } from "../lib/reasoningEfforts";

export const FRONTIER_COMMANDS = {
  listProviders: "frontier_list_providers",
  connectProvider: "frontier_connect_provider",
  disconnectProvider: "frontier_disconnect_provider",
  setProviderEnabled: "frontier_set_provider_enabled",
  refreshProviderModels: "frontier_refresh_provider_models",
  listModelEndpoints: "frontier_list_model_endpoints",
  setModelRouting: "frontier_set_model_routing",
  saveCustomProvider: "frontier_save_custom_provider",
  deleteCustomProvider: "frontier_delete_custom_provider",
  saveManualModels: "frontier_save_manual_models",
} as const;

/** Built-in-only provider identity. Custom profiles carry `custom:<uuid>`
 *  references, which are NOT in this union — use `FrontierProviderRef` at the
 *  provider/model boundary. */
export type FrontierProviderId =
  | "openai"
  | "chatgpt"
  | "cline-pass"
  | "xai"
  | "claude-subscription"
  | "anthropic"
  | "google"
  | "openrouter"
  | "nvidia";
/** Any routable provider: built-in ids and custom references alike. */
export type FrontierProviderRef = string;
export type FrontierProviderKind = "api-key" | "subscription";
export type FrontierProviderSource = "builtin" | "custom";

export type FrontierApiFormat = "openai-chat-completions" | "openai-responses" | "anthropic-messages";

export interface FrontierModelCapabilities {
  vision: boolean;
  tools: boolean;
}

export type FrontierModelReasoning =
  | { mode: "none" }
  | { mode: "toggle"; onValue: string }
  | { mode: "thinking-toggle" }
  | { mode: "levels"; values: string[]; default: string };

export interface CustomFrontierModel {
  id: string;
  name?: string | null;
  contextWindow: number;
  maxOutputTokens?: number | null;
  capabilities: FrontierModelCapabilities;
  reasoning: FrontierModelReasoning;
}

export interface CustomFrontierProvider {
  /** `custom:<uuid>`; empty when creating — the backend mints one. */
  id: string;
  name: string;
  apiFormat: FrontierApiFormat;
  baseUrl: string;
  apiKeyRequired: boolean;
  enabled: boolean;
  models: CustomFrontierModel[];
}

export interface SaveCustomProviderRequest {
  provider: CustomFrontierProvider;
  /** Blank/absent means "keep the stored credential". */
  apiKey?: string | null;
  /** Explicit clear; only honored for optional-key profiles. */
  clearApiKey?: boolean;
}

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
  provider: FrontierProviderRef;
  contextWindow: number;
  maxOutputTokens?: number | null;
  pricing?: FrontierPrice;
  /** Reasoning-effort levels the provider's catalog says this model accepts
   *  (OpenRouter `reasoning.supported_efforts`, or a custom profile's explicit
   *  levels). Absent = unknown; the composer picker filters to this set when
   *  present. An explicit empty set is "known to have no control". */
  supportedReasoningEfforts?: string[] | null;
  /** The default level for that same vocabulary, when known. */
  defaultReasoningEffort?: string | null;
  /** §2 ReasoningCapability for this (provider, model, route): the richer
   *  discovery object (exact | gateway_vocab | native_budget | no_control |
   *  unknown). Absent until the backend producer lands; the array above is
   *  the legacy fallback consumed by reasoningCapabilityView(). */
  reasoningCapability?: IpcReasoningCapability | null;
  /** Explicit capability metadata for custom/manual rows. */
  capabilities?: FrontierModelCapabilities | null;
  /** Explicit reasoning configuration for custom/manual rows. */
  reasoning?: FrontierModelReasoning | null;
  /** Unix seconds for release ordering: declared release date or a provider
   *  creation/release timestamp. Missing values sort last. */
  declaredReleaseAt?: number | null;
  /** Unix seconds: when this provider began listing this model. OpenRouter is
   *  the only one that reports it, and it is what OpenRouter's list sorts by —
   *  it maintains itself as OpenRouter adds and drops models. */
  hostedAt?: number | null;
}

export interface FrontierProviderCard {
  id: FrontierProviderRef;
  label: string;
  description: string;
  kind: FrontierProviderKind;
  source: FrontierProviderSource;
  /** Custom profiles: the endpoint the profile points at. Absent for built-ins,
   *  whose endpoint is not editable. */
  baseUrl?: string | null;
  /** Custom profiles: the protocol this profile speaks. */
  apiFormat?: FrontierApiFormat | null;
  /** Whether activation requires a stored API key. Custom profiles may opt
   *  out; every built-in API-key provider requires one. */
  apiKeyRequired: boolean;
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
  provider: FrontierProviderRef;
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
  provider: FrontierProviderRef,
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
  provider: FrontierProviderRef,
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

export async function disconnectFrontierProvider(provider: FrontierProviderRef): Promise<FrontierProviderCard> {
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
export async function refreshFrontierProviderModels(provider: FrontierProviderRef): Promise<FrontierProviderCard> {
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

export async function setFrontierProviderEnabled(provider: FrontierProviderRef, enabled: boolean): Promise<FrontierProviderCard> {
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

/** Create or update a custom provider profile. Returns the refreshed list,
 *  since a save can add a card that did not exist before. */
export async function saveFrontierCustomProvider(request: SaveCustomProviderRequest): Promise<FrontierProviderList> {
  return invoke<FrontierProviderList>(FRONTIER_COMMANDS.saveCustomProvider, { request });
}

/** Delete a custom provider, its models and its stored credential. */
export async function deleteFrontierCustomProvider(provider: string): Promise<FrontierProviderList> {
  return invoke<FrontierProviderList>(FRONTIER_COMMANDS.deleteCustomProvider, { provider });
}

/** Replace the manual model rows for a built-in provider (NVIDIA). */
export async function saveFrontierManualModels(provider: string, models: CustomFrontierModel[]): Promise<FrontierProviderList> {
  return invoke<FrontierProviderList>(FRONTIER_COMMANDS.saveManualModels, { provider, models });
}
