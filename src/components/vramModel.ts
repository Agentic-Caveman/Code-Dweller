// ---------------------------------------------------------------------------
// vramModel — KV metadata helpers plus legacy diagnostic estimators.
import type { ModelProfile } from "../ipc/sidecar";

export type KvMode = "unified" | "reserved";

export interface ResolvedKvContext {
  mode: KvMode;
  parallel: number;
  totalContext: number;
  contextPerSlot?: number;
}

/** Resolve the server-level KV budget used by both the UI projection and launch. */
export function resolveKvContext(profile: Pick<ModelProfile, "kvMode" | "contextPerSlot" | "ctxSize" | "parallel" | "parallelSlots">): ResolvedKvContext {
  const mode = profile.kvMode ?? "unified";
  const rawParallel = Number(profile.parallel ?? profile.parallelSlots ?? 4);
  const parallel = Math.floor(rawParallel);
  if (!Number.isSafeInteger(parallel) || parallel <= 0) {
    throw new Error("KV parallel slot count must be greater than zero.");
  }
  if (mode === "reserved") {
    const rawContextPerSlot = Number(profile.contextPerSlot ?? profile.ctxSize ?? 4096);
    const contextPerSlot = Math.floor(rawContextPerSlot);
    if (!Number.isSafeInteger(contextPerSlot) || contextPerSlot <= 0) {
      throw new Error("Reserved KV context per slot must be greater than zero.");
    }
    const totalContext = contextPerSlot * parallel;
    if (!Number.isSafeInteger(totalContext)) throw new Error("Reserved KV context exceeds the supported limit.");
    return { mode, parallel, contextPerSlot, totalContext };
  }
  const rawTotalContext = Number(profile.ctxSize ?? 4096);
  const totalContext = Math.floor(rawTotalContext);
  if (!Number.isSafeInteger(totalContext) || totalContext <= 0) {
    throw new Error("Unified KV context size must be greater than zero.");
  }
  return { mode: "unified", parallel, totalContext };
}
// ---------------------------------------------------------------------------

export const BYTES_PER_MIB = 1024 * 1024;
export const MIB_PER_GIB = 1024;

/**
 * VRAM held per active GPU by the CUDA runtime, the driver working set, and
 * allocator fragmentation before any model data lands. llama.cpp on CUDA
 * reserves a few hundred MiB per device regardless of model size.
 */
export const PER_GPU_VRAM_RESERVE_MIB = 384;

const DEFAULT_ESTIMATE_BATCH_SIZE = 2048;
const DEFAULT_ESTIMATE_UBATCH_SIZE = 512;
const COMPUTE_BUFFER_FLOOR_MIB = 640;
const COMPUTE_GRAPH_BASE_MIB = 128;
const ATTENTION_SCORE_BYTES = 8;
const LOGITS_BATCH_CAP = 256;
const LOGITS_VOCAB_SIZE = 128000;
const LOGITS_BYTES_PER_TOKEN = 2;
const LOGITS_MAIN_GPU_BIAS = 1.2;

/** Bytes per stored element for each KV cache quantization type. */
export const KV_CACHE_BYTE_COST: Record<string, number> = {
  f32: 4,
  f16: 2,
  q8_0: 1,
  q4_0: 0.5,
  q4_1: 0.5,
  iq4_nl: 0.5,
  q5_0: 0.625,
  q5_1: 0.625,
};

export function kvCacheByteCost(cacheType: string | null | undefined): number {
  if (cacheType && cacheType in KV_CACHE_BYTE_COST) return KV_CACHE_BYTE_COST[cacheType];
  return KV_CACHE_BYTE_COST.f16;
}

/**
 * GGUF stores `*.attention.head_count_kv` either as a single number (uniform
 * across blocks) or as a per-block array (sparse / sliding-window attention).
 * Normalize both to an average head count and an attention-layer count.
 */
export function resolveKvHeadMetadata(
  raw: number | number[] | null | undefined,
): { nKvHeads: number | null; nAttentionLayers: number | null } {
  if (raw === null || raw === undefined) return { nKvHeads: null, nAttentionLayers: null };
  if (Array.isArray(raw)) {
    const positive = raw.filter((value) => value > 0);
    const sum = positive.reduce((total, value) => total + value, 0);
    return {
      nKvHeads: sum > 0 && positive.length > 0 ? sum / positive.length : null,
      nAttentionLayers: positive.length > 0 ? positive.length : null,
    };
  }
  return { nKvHeads: raw > 0 ? raw : null, nAttentionLayers: null };
}

/**
 * Bytes of KV cache consumed per context token across *all* attention layers,
 * accounting for separate key/value head dimensions and independent K and V
 * cache quantization.
 */
export function kvCostPerTokenBytes(params: {
  keyLength: number | null | undefined;
  valueLength: number | null | undefined;
  totalKvHeadsAcrossLayers: number;
  cacheTypeK: string;
  cacheTypeV: string;
}): number {
  const keyLength = Number(params.keyLength);
  const valueLength = Number(params.valueLength);
  if (
    !Number.isFinite(keyLength) ||
    !Number.isFinite(valueLength) ||
    !Number.isFinite(params.totalKvHeadsAcrossLayers) ||
    keyLength <= 0 ||
    valueLength <= 0 ||
    params.totalKvHeadsAcrossLayers <= 0
  ) {
    return 0;
  }
  const keyBytes = keyLength * kvCacheByteCost(params.cacheTypeK);
  const valueBytes = valueLength * kvCacheByteCost(params.cacheTypeV);
  return (keyBytes + valueBytes) * params.totalKvHeadsAcrossLayers;
}

/** GGUF sizing metadata needed to derive the per-token KV cost. */
export interface ModelKvMetadata {
  layerCount?: number | null;
  nKvHeads?: number | null;
  nAttentionLayers?: number | null;
  headCount?: number | null;
  headCountKv?: number | number[] | null;
  embeddingLength?: number | null;
  keyLength?: number | null;
  valueLength?: number | null;
}

/**
 * Derive {@link kvCostPerTokenBytes} from a model's GGUF metadata.
 */
export function modelKvCostPerTokenBytes(
  meta: ModelKvMetadata,
  cacheTypeK: string,
  cacheTypeV: string,
): number {
  const resolved = resolveKvHeadMetadata(meta.headCountKv);
  const kvHeads = resolved.nKvHeads ?? meta.nKvHeads ?? null;
  const attentionLayers = meta.nAttentionLayers ?? resolved.nAttentionLayers ?? null;
  const scalarHeadCountKv = Array.isArray(meta.headCountKv) ? undefined : meta.headCountKv ?? undefined;
  const groupedKv = meta.embeddingLength && meta.headCount && scalarHeadCountKv
    ? (meta.embeddingLength / meta.headCount) * scalarHeadCountKv
    : undefined;
  const keyLength = meta.keyLength ?? groupedKv ?? meta.embeddingLength ?? null;
  const valueLength = meta.valueLength ?? groupedKv ?? keyLength;
  const layerCount = meta.layerCount ?? 0;
  const attentionLayerCount = attentionLayers && attentionLayers > 0 ? attentionLayers : layerCount;
  const totalKvHeadsAcrossLayers = Array.isArray(meta.headCountKv)
    ? meta.headCountKv.filter((value) => value > 0).reduce((sum, value) => sum + value, 0)
    : (kvHeads && kvHeads > 0 ? kvHeads : 0) * attentionLayerCount;
  return kvCostPerTokenBytes({
    keyLength,
    valueLength,
    totalKvHeadsAcrossLayers,
    cacheTypeK,
    cacheTypeV,
  });
}

export interface VramEstimateInput {
  sizeMb: number;
  nLayers: number;
  gpuLayers: number;
  ctxSize: number;
  batchSize: number;
  ubatchSize: number;
  kvCostPerTokenBytes: number;
  observedComputeBufferMiB?: number | null;
}

export interface VramEstimate {
  weightsMiB: number;
  kvMiB: number;
  computeMiB: number;
  totalMiB: number;
}

function offloadFraction(gpuLayers: number, nLayers: number): number {
  if (!Number.isFinite(gpuLayers) || !Number.isFinite(nLayers) || nLayers <= 0) return 0;
  return Math.min(1, Math.max(0, gpuLayers) / nLayers);
}

function positiveInteger(value: number, fallback: number): number {
  const normalized = Math.floor(Number(value));
  return Number.isFinite(normalized) && normalized > 0 ? normalized : fallback;
}

function estimateComputeBufferMiB(input: VramEstimateInput): number {
  const ctxSize = positiveInteger(input.ctxSize, 1);
  const batchSize = positiveInteger(input.batchSize, DEFAULT_ESTIMATE_BATCH_SIZE);
  const ubatchSize = positiveInteger(input.ubatchSize, DEFAULT_ESTIMATE_UBATCH_SIZE);
  const attentionMiB = (ubatchSize * ctxSize * ATTENTION_SCORE_BYTES) / BYTES_PER_MIB;
  const logitsBatch = Math.min(batchSize, LOGITS_BATCH_CAP);
  const logitsMiB = (
    logitsBatch *
    LOGITS_VOCAB_SIZE *
    LOGITS_BYTES_PER_TOKEN *
    LOGITS_MAIN_GPU_BIAS
  ) / BYTES_PER_MIB;
  return Math.ceil(Math.max(COMPUTE_BUFFER_FLOOR_MIB, COMPUTE_GRAPH_BASE_MIB + attentionMiB + logitsMiB));
}

/**
 * Estimate GPU VRAM for a given offload + context, as distinct line items.
 */
export function estimateVram(input: VramEstimateInput): VramEstimate {
  const fraction = offloadFraction(input.gpuLayers, input.nLayers);
  const weightsMiB = Math.max(0, input.sizeMb) * fraction;
  const kvBytes = Math.max(0, input.kvCostPerTokenBytes) * Math.max(0, input.ctxSize);
  const kvMiB = (kvBytes / BYTES_PER_MIB) * fraction;
  const computeMiB = input.observedComputeBufferMiB && input.observedComputeBufferMiB > 0
    ? input.observedComputeBufferMiB
    : estimateComputeBufferMiB(input);
  return {
    weightsMiB,
    kvMiB,
    computeMiB,
    totalMiB: weightsMiB + kvMiB + computeMiB,
  };
}

export function fitGpuLayers(params: {
  sizeMb: number;
  nLayers: number;
  ctxSize: number;
  batchSize: number;
  ubatchSize: number;
  kvCostPerTokenBytes: number;
  budgetMiB: number;
  observedComputeBufferMiB?: number | null;
}): number {
  if (
    !Number.isFinite(params.sizeMb) ||
    !Number.isFinite(params.nLayers) ||
    !Number.isFinite(params.budgetMiB) ||
    params.sizeMb <= 0 ||
    params.nLayers <= 0
  ) {
    return 0;
  }
  let fitted = 0;
  for (let layers = params.nLayers; layers >= 0; layers--) {
    const est = estimateVram({
      sizeMb: params.sizeMb,
      nLayers: params.nLayers,
      gpuLayers: layers,
      ctxSize: params.ctxSize,
      batchSize: params.batchSize,
      ubatchSize: params.ubatchSize,
      kvCostPerTokenBytes: params.kvCostPerTokenBytes,
      observedComputeBufferMiB: params.observedComputeBufferMiB,
    });
    if (est.totalMiB <= params.budgetMiB) {
      fitted = layers;
      break;
    }
  }
  return Math.max(0, Math.min(params.nLayers, fitted));
}

export function maxContextForBudget(params: {
  sizeMb: number;
  nLayers: number;
  gpuLayers: number;
  batchSize: number;
  ubatchSize: number;
  kvCostPerTokenBytes: number;
  budgetMiB: number;
  step: number;
  modelContextMax: number;
  observedComputeBufferMiB?: number | null;
}): number {
  const step = params.step > 0 ? params.step : 1024;
  const cap = params.modelContextMax > 0 ? params.modelContextMax : 262144;

  let low = 0;
  let high = Math.floor(cap / step) * step;
  while (low < high) {
    const mid = Math.ceil(((low + high) / 2) / step) * step;
    const estimate = estimateVram({
      sizeMb: params.sizeMb,
      nLayers: params.nLayers,
      gpuLayers: params.gpuLayers,
      ctxSize: mid,
      batchSize: params.batchSize,
      ubatchSize: params.ubatchSize,
      kvCostPerTokenBytes: params.kvCostPerTokenBytes,
      observedComputeBufferMiB: params.observedComputeBufferMiB,
    });
    if (estimate.totalMiB <= params.budgetMiB) low = mid;
    else high = mid - step;
  }
  return Math.max(0, Math.min(cap, low));
}
