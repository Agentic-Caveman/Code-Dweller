import type { FrontierProviderCard } from "../ipc/frontier";
import type { LocalServerStatus, ModelLibraryEntry } from "../ipc/modelControl";
import type { SubscriptionModel } from "../ipc/subscription";
import type { IpcReasoningCapability } from "../lib/reasoningEfforts";
import { apiModelSupportsFast } from "../lib/fastMode";

export type ModelKind = "local" | "frontier" | "subscription";
export type ModelAvailability = "available" | "unavailable" | "disconnected" | "capacity-exhausted";

export interface ModelCapabilities {
  vision?: boolean | null;
  tools?: boolean | null;
  reasoning?: boolean | null;
  [key: string]: unknown;
}

export interface CanonicalModel {
  key: string;
  modelId: string;
  label: string;
  kind: ModelKind;
  providerId: string;
  providerLabel: string;
  logoKey: string;
  favorite: boolean;
  availability: ModelAvailability;
  loadedServerIds: string[];
  activeSessionCount: number;
  /**
   * The secondary line: parameters, quantisation and file size for a local
   * model. Two files of one model differ only here.
   */
  detail?: string;
  /**
   * A favourite no source accounts for: a local file that was deleted, or a
   * hosted model the provider's catalog no longer lists. The row is kept so
   * the star is still there to clear, and shown struck through; un-favouriting
   * drops it from every list, because the entry only existed to hold the
   * favourite.
   */
  missing?: boolean;
  /**
   * A favourite the catalog has not been able to look up yet, because no
   * source has loaded. Distinct from `missing`: "we haven't looked" is not
   * "it's gone". Shown dimmed rather than struck through, and still not
   * selectable — there is nothing to select until the real entry arrives.
   */
  pending?: boolean;
  capabilities: ModelCapabilities;
  contextMax: number | null;
  /** Distinct output ceiling for hosted models. Mirrors the Frontier DTO's
  *  `maxOutputTokens` so the activation path can forward it. */
  maxOutputTokens?: number | null;
  pricing?: unknown;
  isFree?: boolean;
  /** Reasoning-effort levels the provider's catalog records for this model
   *  (OpenRouter only today). `null`/absent = unknown — the composer then
   *  shows no selector at all and offers a refresh; there is no generic
   *  fallback effort scale anywhere in the app. */
  supportedReasoningEfforts?: string[] | null;
  /** Provider/account catalog default for the same reasoning vocabulary. */
  defaultReasoningEffort?: string | null;
  /** §2 ReasoningCapability for this (provider, model, route) when the
   *  backend producer supplies it; drives gateway_vocab options and the
   *  native numeric budget control through reasoningCapabilityView(). */
  reasoningCapability?: IpcReasoningCapability | null;
  /** The route offers fast mode for this model: the ChatGPT subscription's
   *  account catalog says so, or the documented per-model table does
   *  (lib/fastMode.ts). Drives the ⚡ badge and the composer's toggle. */
  supportsFast?: boolean;
  /**
   * Best available model date for sorting: declared release date, or a
   * provider-supplied creation/release timestamp. Missing values sort last.
   */
  declaredReleaseAt?: number | null;
  /**
   * Unix seconds: when the provider began listing this model. OpenRouter only.
   * Its list sorts by this because it needs no maintenance — a model
   * OpenRouter adds arrives at the top on its own, and one it drops disappears.
   */
  hostedAt?: number | null;
}

export interface CanonicalProvider {
  id: string;
  label: string;
  kind: ModelKind;
  connected: boolean;
  modelKeys: string[];
}

export interface SubscriptionCatalogSource {
  label: string;
  connected: boolean;
  models: SubscriptionModel[];
}

export interface CatalogSources {
  localModels: ModelLibraryEntry[];
  localServers: LocalServerStatus[];
  frontierProviders: FrontierProviderCard[];
  subscriptionProviders: Record<string, SubscriptionCatalogSource>;
  favorites: ReadonlySet<string>;
  /**
   * The sources that have actually answered — `catalogSourceKey` values. A
   * favourite is only declared gone when the one source that could have
   * produced it has been heard from, so a provider that is slow, offline or
   * failing leaves its own favourites pending and no one else's. This used to
   * be a single boot-wide `loaded` flag, which meant one slow provider
   * condemned every favourite in the app.
   *
   * Absent means "assume everything answered", for callers that genuinely
   * hold complete sources.
   */
  confirmedSources?: ReadonlySet<string>;
}

export interface CanonicalCatalog {
  models: CanonicalModel[];
  providers: CanonicalProvider[];
  modelsByKey: Record<string, CanonicalModel>;
  providersById: Record<string, CanonicalProvider>;
}

/**
 * The brand words a local model's own identity can contain, for the logo.
 *
 * Local files carry no provider, so the icon has to come from the model
 * itself. Matched first against known model-family provenance, then its
 * self-declared header identity, display name and filename, and finally
 * against the publisher — but only where the organisation is one of these
 * brands rather than a bare uploader handle. Anything unmatched falls to the
 * architecture logo or the lettered placeholder.
 */
const LOCAL_BRANDS: Array<[RegExp, string]> = [
  [/\bqw(en|opus|ythos)/i, "qwen"],
  [/\bgemma/i, "gemma"],
  [/\bllama/i, "meta"],
  [/\bmistral|mixtral|\bmagistral/i, "mistral"],
  [/\bdeepseek/i, "deepseek"],
  [/\bnemotron|\bnvidia/i, "nvidia"],
  [/\bglm\b|\bzhipu/i, "glm"],
  [/\bphi-?\d/i, "microsoft"],
  [/\bgpt-?oss|\bopenai/i, "openai"],
  [/\bclaude|\banthropic/i, "anthropic"],
  [/\bgrok|\bxai/i, "xai"],
  [/\bcommand-?r|\bcohere/i, "cohere"],
  [/\bfalcon/i, "falcon"],
  [/\bgranite/i, "ibm"],
  [/\byi-?\d|\b01-ai/i, "yi"],
  [/\binternlm/i, "internlm"],
  [/\bminimax/i, "minimax"],
  [/\bkimi|\bmoonshot/i, "moonshot"],
  [/\blfm\d|\bliquid/i, "liquid"],
  [/\bhermes|\bnous/i, "nousresearch"],
  [/\bthinking[-_ ]?machines/i, "thinkingmachines"],
];

/**
 * Model-family provenance: recognised model families whose names carry no
 * brand word, mapped to the organisation that actually created them.
 *
 * This answers "who made this model?", not "what is it built from?" — a
 * Qwen-derived fine-tune keeps its own creator. Entries must be factual
 * provenance for a whole family (valid across quantizations and filenames),
 * not per-file exceptions:
 *
 * - Muse Glimmer / Muse Spark are Meta's open agentic models
 *   (huggingface.co/meta-models).
 * - Ornith 1.0 is Deep Reinforce AI's self-scaffolding coding family
 *   (huggingface.co/ornith-ai).
 * - Nex N2 / Nex AGI models come from the Shanghai Innovation Institute
 *   alliance (huggingface.co/nex-agi).
 */
const MODEL_CREATOR_BRANDS: Array<[RegExp, string]> = [
  [/\bmimo\b/i, "xiaomimimo"],
  [/\bmuse[-_ ]?(glimmer|spark)/i, "meta"],
  [/\bternary[-_ ]+bonsai\b/i, "prism-ml"],
  // Cyber-Tiel has a banner but no standalone mark; its declared base is Ornith.
  [/\bcyber[-_ ]?tiel[-_ ]?coder\b/i, "ornith-ai"],
  [/\bornith\b/i, "ornith-ai"],
  [/(?:^|[^a-z0-9])inkling(?=$|[^a-z0-9]|\d)/i, "thinkingmachines"],
  [/\bnex[-_ ]?(n\d|pro|mini|agi)\b/i, "nex-agi"],
];

/**
 * Architecture brands — a fallback used when no actual provenance can be
 * established: an anonymous or renamed file whose header declares nothing
 * better than what it was built from.
 */
const ARCH_BRANDS: Array<[RegExp, string]> = [
  [/^qwen/i, "qwen"],
  [/^gemma/i, "gemma"],
  [/^llama|^mllama/i, "meta"],
  [/^mistral|^mixtral/i, "mistral"],
  [/^deepseek/i, "deepseek"],
  [/^phi/i, "microsoft"],
  [/^gptoss|^gpt-oss|^gpt2|^gptneox/i, "openai"],
  [/^command-?r|^cohere/i, "cohere"],
  [/^glm|^chatglm/i, "glm"],
  [/^falcon/i, "falcon"],
  [/^granite/i, "ibm"],
  [/^internlm/i, "internlm"],
  [/^minicpm|^minimax/i, "minimax"],
  [/^nemotron/i, "nvidia"],
  [/^lfm/i, "liquid"],
  [/^bert|^nomic/i, "nomic"],
  [/^inkling(?:2)?(?:_loop)?$/i, "thinkingmachines"],
];

/**
 * What a local model says about itself, as far as branding is concerned.
 *
 * `headerName` / `headerBasename` are the converter-written `general.name` and
 * `general.basename` from the GGUF header — the model's self-declared
 * identity, and the highest-quality text provenance is resolved against.
 */
export interface LocalModelIdentity {
  name: string;
  displayName?: string | null;
  organization?: string | null;
  architecture?: string | null;
  headerName?: string | null;
  headerBasename?: string | null;
}

function firstIdentityBrand(
  texts: Array<string | null | undefined>,
  table: Array<[RegExp, string]>,
): string | null {
  for (const text of texts) {
    const candidate = text?.trim();
    if (!candidate) continue;
    for (const [pattern, brand] of table) {
      if (pattern.test(candidate)) return brand;
    }
  }
  return null;
}

/**
 * The logo key for a local model.
 *
 * The question this answers is who created the model, not what architecture
 * the GGUF happens to use. Architecture deliberately comes last among the real
 * candidates: it describes what a model was built *from*, not what it *is* —
 * a Qwen-derived model called Ornith must wear Ornith's creator's logo, not
 * Qwen's. Precedence:
 *
 * 1. Known provenance: the model identity (header name/basename, then display
 *    name and filename) matches a known model family in the creator table.
 * 2. A recognisable creator/model brand embedded in the identity itself.
 * 3. The publisher — but only where the organisation itself is a known creator
 *    brand. A bare uploader handle would put quantizers' avatars on models
 *    they never made, so unknown organisations are ignored here.
 * 4. The base architecture's brand, when actual provenance cannot be
 *    established (anonymous or renamed files with no usable metadata).
 * 5. `local`, the lettered placeholder, for anything truly unrecognisable.
 */
export function localLogoKey(identity: LocalModelIdentity): string {
  const identityTexts = [
    identity.headerName,
    // The display name falls back to the prettified filename when the header
    // wrote no readable name, so both are covered by one check.
    identity.displayName || identity.name,
    identity.name,
  ];

  const creator = firstIdentityBrand(identityTexts, MODEL_CREATOR_BRANDS);
  if (creator) return creator;

  const branded = firstIdentityBrand(identityTexts, LOCAL_BRANDS);
  if (branded) return branded;

  const org = identity.organization?.trim();
  const orgBrand = org ? firstIdentityBrand([org], LOCAL_BRANDS) : null;
  if (orgBrand) return orgBrand;

  if (identity.architecture) {
    for (const [pattern, brand] of ARCH_BRANDS) {
      if (pattern.test(identity.architecture)) return brand;
    }
  }
  return "local";
}

/** Whole GB above a gigabyte, one decimal below it — the list has no room for more. */
function formatModelSize(bytes: number): string {
  if (!Number.isFinite(bytes) || bytes <= 0) return "";
  const gb = bytes / 1_073_741_824;
  return gb >= 1 ? `${gb.toFixed(1)} GB` : `${Math.round(bytes / 1_048_576)} MB`;
}

const MODEL_KIND_ORDER: Record<ModelKind, number> = {
  local: 0,
  frontier: 1,
  subscription: 2,
};

export function canonicalModelKey(kind: ModelKind, providerId: string, modelId: string): string {
  return `${kind}:${providerId}:${modelId}`;
}

/** The source that owns a model: the one whose silence means "not yet known"
 *  and whose answer means "genuinely not there". Local models and frontier
 *  providers come from local state, so they are one source each; a
 *  subscription provider is its own account and its own network call. */
export function catalogSourceKey(kind: ModelKind, providerId: string): string {
  return kind === "subscription" ? `subscription:${providerId}` : kind;
}

function modelIdFromFavorite(value: string): { kind: ModelKind; providerId: string; modelId: string } | null {
  const stable = /^(local|frontier|subscription):([^:]+):(.+)$/.exec(value);
  if (stable) {
    return { kind: stable[1] as ModelKind, providerId: stable[2], modelId: stable[3] };
  }
  if (value.startsWith("sub:")) {
    return { kind: "subscription", providerId: "chatgpt", modelId: value.slice(4) };
  }
  if (value.trim()) {
    return { kind: "local", providerId: "local", modelId: value };
  }
  return null;
}

export function favoriteAliases(model: CanonicalModel): string[] {
  const aliases = [model.key];
  if (model.kind === "local") aliases.push(model.modelId);
  if (model.kind === "subscription") aliases.push(`sub:${model.modelId}`);
  return aliases;
}

function isFavorite(model: CanonicalModel, favorites: ReadonlySet<string>): boolean {
  return favoriteAliases(model).some((alias) => favorites.has(alias));
}

function localAvailability(server: LocalServerStatus | undefined): ModelAvailability {
  if (!server) return "available";
  if (server.unloadFailed || server.orphanPid) return "unavailable";
  return "available";
}

function compareModels(left: CanonicalModel, right: CanonicalModel): number {
  const leftPlaceholder = left.availability === "unavailable" && left.loadedServerIds.length === 0;
  const rightPlaceholder = right.availability === "unavailable" && right.loadedServerIds.length === 0;
  if (leftPlaceholder !== rightPlaceholder) return leftPlaceholder ? 1 : -1;
  const kind = MODEL_KIND_ORDER[left.kind] - MODEL_KIND_ORDER[right.kind];
  if (kind !== 0) return kind;
  const provider = left.providerLabel.localeCompare(right.providerLabel);
  if (provider !== 0) return provider;
  return left.label.localeCompare(right.label) || left.key.localeCompare(right.key);
}

export function buildCanonicalCatalog(sources: CatalogSources): CanonicalCatalog {
  const modelsByKey = new Map<string, CanonicalModel>();
  const providersById = new Map<string, CanonicalProvider>();
  const addProvider = (provider: CanonicalProvider) => {
    const existing = providersById.get(provider.id);
    if (!existing) {
      providersById.set(provider.id, provider);
      return provider;
    }
    existing.connected = existing.connected || provider.connected;
    existing.modelKeys = [...new Set([...existing.modelKeys, ...provider.modelKeys])];
    return existing;
  };
  const addModel = (model: CanonicalModel) => {
    const existing = modelsByKey.get(model.key);
    if (existing) {
      existing.loadedServerIds = [...new Set([...existing.loadedServerIds, ...model.loadedServerIds])].sort();
      existing.activeSessionCount = Math.max(existing.activeSessionCount, model.activeSessionCount);
      existing.favorite = existing.favorite || model.favorite;
      if (existing.availability !== "available") existing.availability = model.availability;
      return existing;
    }
    modelsByKey.set(model.key, model);
    return model;
  };

  const localProvider = addProvider({
    id: "local",
    label: "Local",
    kind: "local",
    connected: true,
    modelKeys: [],
  });
  for (const source of sources.localModels) {
    // Projectors, speculative draft modules and embedding models live in the
    // same folder but are not things you can hold a conversation with. They
    // are chosen through their own selectors in the local settings.
    if (source.role !== "llm") continue;
    const servers = sources.localServers.filter((server) => server.modelId === source.id);
    const loadedServerIds = servers.filter((server) => server.loaded && !server.orphanPid).map((server) => server.serverId).sort();
    const model = addModel({
      key: canonicalModelKey("local", "local", source.id),
      modelId: source.id,
      // The header-derived name, which is the only one that reliably tells two
      // builds of the same model apart once the quantisation is shown beside it.
      label: source.displayName || source.name || source.id.split(/[\\/]/).pop() || source.id,
      kind: "local",
      providerId: "local",
      providerLabel: "Local",
      logoKey: localLogoKey({
        name: source.name || source.id,
        displayName: source.displayName,
        organization: source.organization,
        architecture: source.architecture,
        headerName: source.generalName,
        headerBasename: source.generalBasename,
      }),
      favorite: false,
      availability: localAvailability(servers.find((server) => server.unloadFailed || server.orphanPid)),
      loadedServerIds,
      activeSessionCount: servers.reduce((count, server) => count + server.activeOwners.filter((owner) => Boolean(owner.sessionId)).length, 0),
      detail: [
        source.paramsLabel,
        source.quant && source.quant !== "GGUF" ? source.quant : null,
        formatModelSize(source.sizeBytes),
      ]
        .filter(Boolean)
        .join(" · "),
      capabilities: {},
      contextMax: source.contextLength || null,
    });
    model.favorite = isFavorite(model, sources.favorites);
    localProvider.modelKeys.push(model.key);
  }

  for (const provider of sources.frontierProviders) {
    if (provider.kind !== "api-key") continue;
    const canonicalProvider = addProvider({
      id: provider.id,
      label: provider.label,
      kind: "frontier",
      connected: provider.connected,
      modelKeys: [],
    });
    // A disabled custom profile stays listed on its card but must not expose
    // routable models: its entries would be selectable and then fail.
    const servesModels = provider.source !== "custom" || provider.enabled;
    for (const source of provider.models) {
      const model = addModel({
        key: canonicalModelKey("frontier", provider.id, source.id),
        modelId: source.id,
        label: source.name || source.id,
        kind: "frontier",
        providerId: provider.id,
        providerLabel: provider.label,
        logoKey: provider.source === "custom" ? "custom" : provider.id,
        favorite: false,
        availability: provider.connected && servesModels ? "available" : "disconnected",
        loadedServerIds: [],
        activeSessionCount: 0,
        capabilities: {
          vision: source.capabilities?.vision ?? null,
          tools: source.capabilities?.tools ?? null,
          reasoning: source.reasoning ? source.reasoning.mode !== "none" : null,
        },
        contextMax: source.contextWindow || null,
        maxOutputTokens: source.maxOutputTokens ?? null,
        pricing: source.pricing,
        supportedReasoningEfforts: source.supportedReasoningEfforts ?? null,
        defaultReasoningEffort: source.defaultReasoningEffort ?? null,
        reasoningCapability: source.reasoningCapability ?? null,
        supportsFast: apiModelSupportsFast(provider.id, source.id),
        declaredReleaseAt: source.declaredReleaseAt ?? null,
        hostedAt: source.hostedAt ?? null,
      });
      model.favorite = isFavorite(model, sources.favorites);
      canonicalProvider.modelKeys.push(model.key);
    }
  }

  for (const [providerId, provider] of Object.entries(sources.subscriptionProviders)) {
    const canonicalProvider = addProvider({
      id: providerId,
      label: provider.label,
      kind: "subscription",
      connected: provider.connected,
      modelKeys: [],
    });
    for (const source of provider.models) {
      const model = addModel({
        key: canonicalModelKey("subscription", providerId, source.id),
        modelId: source.id,
        label: source.label || source.id,
        kind: "subscription",
        providerId,
        providerLabel: provider.label,
        logoKey: providerId,
        favorite: false,
        availability: provider.connected ? "available" : "disconnected",
        loadedServerIds: [],
        activeSessionCount: 0,
        capabilities: {},
        contextMax: source.effective_context_window || source.max_context_window || source.context_window || null,
        maxOutputTokens: source.max_output_tokens ?? null,
        isFree: source.is_free === true,
        supportedReasoningEfforts: source.supported_reasoning_efforts ?? null,
        defaultReasoningEffort: source.default_reasoning_effort ?? null,
        reasoningCapability: source.reasoningCapability ?? source.reasoning_capability ?? null,
        supportsFast: source.supports_fast === true || apiModelSupportsFast(providerId, source.id),
        declaredReleaseAt: source.declared_release_at ?? null,
      });
      model.favorite = isFavorite(model, sources.favorites);
      canonicalProvider.modelKeys.push(model.key);
    }
  }

  for (const favorite of sources.favorites) {
    const parsed = modelIdFromFavorite(favorite);
    if (!parsed) continue;
    const key = canonicalModelKey(parsed.kind, parsed.providerId, parsed.modelId);
    if (modelsByKey.has(key)) continue;
    const pending = sources.confirmedSources
      ? !sources.confirmedSources.has(catalogSourceKey(parsed.kind, parsed.providerId))
      : false;
    const providerLabel = sources.subscriptionProviders[parsed.providerId]?.label
      ?? (parsed.providerId === "chatgpt"
        ? "ChatGPT Subscription"
        : parsed.providerId === "local"
          ? "Local"
          : parsed.providerId);
    const model = addModel({
      key,
      modelId: parsed.modelId,
      label: parsed.modelId.split(/[\\/]/).pop() || parsed.modelId,
      kind: parsed.kind,
      providerId: parsed.providerId,
      providerLabel,
      logoKey: parsed.providerId,
      favorite: true,
      // Until this model's own source answers there is no catalog for it to be
      // absent from, so the row is pending, not missing.
      missing: pending ? undefined : true,
      pending: pending || undefined,
      availability: "unavailable",
      loadedServerIds: [],
      activeSessionCount: 0,
      capabilities: {},
      contextMax: null,
    });
    const provider = addProvider({
      id: parsed.providerId,
      label: providerLabel,
      kind: parsed.kind,
      connected: false,
      modelKeys: [],
    });
    provider.modelKeys.push(model.key);
  }

  const models = [...modelsByKey.values()].sort(compareModels);
  const providers = [...providersById.values()]
    .map((provider) => ({ ...provider, modelKeys: [...new Set(provider.modelKeys)].sort() }))
    .sort((left, right) => left.id.localeCompare(right.id));
  const modelRecord = Object.fromEntries(models.map((model) => [model.key, model]));
  const providerRecord = Object.fromEntries(providers.map((provider) => [provider.id, provider]));
  return { models, providers, modelsByKey: modelRecord, providersById: providerRecord };
}
