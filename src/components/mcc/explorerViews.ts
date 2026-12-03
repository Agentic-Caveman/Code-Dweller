import type {
  ExplorerRepoFile,
  HuggingFaceExplorerResult,
  ModelDownloadRequest,
  ModelGpuInfo,
} from "../../ipc/modelControl";

/**
 * The Explorer's judgement, kept out of the component.
 *
 * Everything here answers one question the old panel never asked: given this
 * machine, what happens if you download this? A list of file names and sizes
 * leaves that to the reader, which is how a 33 GB quant and a 1.5 GB vision
 * projector ended up looking like two equally sensible choices.
 */

/**
 * One downloadable thing in a GGUF repo.
 *
 * Not one file: a repo lists its files, and a file is not a choice. A quant
 * split across five shards is one choice worth 200 GB, and the projector next
 * to it is not a main-model quant at all — it is the vision encoder, useless
 * alone and required alongside. Listing the raw file names put `BF16 · 1.5 GB` in the
 * quant list of a 30B model, which is a projector wearing a quant's clothes.
 */
export interface ExplorerGgufFile {
  /** The first (or only) part — what a download starts from. */
  path: string;
  name: string;
  /** Summed across every part. */
  sizeBytes: number;
  quantization: string;
  role: "weights" | "projector" | "auxiliary";
  /** Every repo path this entry covers, in shard order. */
  parts: string[];
  /** An Unsloth dynamic quant: the same nominal quant, mixed differently, and
   *  worth telling apart from the plain one beside it. */
  dynamic: boolean;
}

/** `Model-Q4_K_M-00002-of-00005.gguf` → `Model-Q4_K_M`. A shard is not a
 *  download; the set of shards is. */
const SHARD = /^(.*)-(\d+)-of-(\d+)$/;

/** `Q4_K_M`, `IQ4_XS`, `Q8_0`, `BF16`, `MXFP4` — but never `QWEN3`. The
 *  convention puts the encoding last, so the last match wins. */
const QUANT_TOKEN = /^(Q\d|IQ\d|NVFP\d|MXFP|FP\d|F16|F32|BF16|F64)/i;

function stemOf(name: string): string {
  return name.replace(/\.gguf$/i, "");
}

function quantOf(stem: string): string {
  const tokens = stem.split(/[-. ]/).filter((part) => QUANT_TOKEN.test(part));
  return tokens.length > 0 ? tokens[tokens.length - 1].toUpperCase() : "GGUF";
}

// Only explicit draft markers qualify. A full model with MTP in the middle
// of its name may include MTP internally and must remain a weights choice.
function isDraftFile(path: string, stem: string): boolean {
  return /(?:^|\/)(?:mtp|dflash2?|draft|dspark|eagle|medusa)(?:\/|$)/i.test(path)
    || /^(?:mtp|dflash2?|draft|dspark|eagle|medusa)(?:[-_.]|$)/i.test(stem)
    || /[-_.]draft(?:[-_.]|$)/i.test(stem);
}

function isOtherAuxiliary(path: string, stem: string): boolean {
  return /(?:^|\/)(?:imatrix|tokenizer)(?:\/|$)/i.test(path)
    || /^(?:imatrix|tokenizer)(?:[-_.]|$)/i.test(stem)
    || /[-_.](?:imatrix|tokenizer)(?:[-_.]|$)/i.test(stem);
}

export function companionLabel(file: ExplorerGgufFile): string {
  if (file.role === "projector") return "Vision projector";
  if (isOtherAuxiliary(file.path, stemOf(file.name))) return "Auxiliary GGUF";
  if (isDraftFile(file.path, stemOf(file.name))) return "Speculative draft";
  return "Auxiliary GGUF";
}

/**
 * Collapse a repo's raw file list into the choices a person actually has.
 *
 * Ordered smallest first with projectors last: size is the only ordering that
 * means anything across quant families, and it is what the machine's VRAM is
 * measured against.
 */
export function groupRepoFiles(files: ExplorerRepoFile[]): ExplorerGgufFile[] {
  const groups = new Map<string, { paths: string[]; sizeBytes: number; stem: string }>();
  for (const file of files) {
    const stem = stemOf(file.name);
    const base = SHARD.exec(stem)?.[1] ?? stem;
    const dir = file.path.slice(0, Math.max(0, file.path.lastIndexOf("/")));
    const key = `${dir}/${base}`;
    const group = groups.get(key) ?? { paths: [], sizeBytes: 0, stem: base };
    group.paths.push(file.path);
    group.sizeBytes += file.sizeBytes;
    groups.set(key, group);
  }

  return [...groups.values()]
    .map((group) => {
      // Shard order is download order: a set fetched out of order is a model
      // that will not load.
      const parts = [...group.paths].sort();
      const projector = /mmproj|mm-proj/i.test(group.stem);
      // Standalone speculative drafters and tokenizer files are not main
      // weight choices. But '-MTP-' inside a *full model* filename is not
      // proof of an auxiliary file: DavidAU and others publish genuine
      // multimillion-parameter model quants with that part of their name.
      const auxiliary = isDraftFile(parts[0], group.stem) || isOtherAuxiliary(parts[0], group.stem);
      return {
        path: parts[0],
        name: parts[0].split("/").pop() ?? parts[0],
        sizeBytes: group.sizeBytes,
        quantization: quantOf(group.stem),
        role: projector ? ("projector" as const) : auxiliary ? ("auxiliary" as const) : ("weights" as const),
        parts,
        dynamic: group.stem.split(/[-./]/).some((part) => part.toUpperCase() === "UD"),
      };
    })
    .sort(
      (left, right) =>
        Number(left.role !== "weights") - Number(right.role !== "weights") ||
        left.sizeBytes - right.sizeBytes ||
        left.name.localeCompare(right.name),
    );
}

export type FitVerdict = "full" | "partial" | "over" | "unverified";

/** Legacy aggregate estimate for callers that have no per-GPU detection. */
const OFFLOAD_HEADROOM_BYTES = 1.5 * 1000 * 1000 * 1000;

export interface QuantChoice {
  file: ExplorerGgufFile;
  verdict: FitVerdict;
  /** Largest identified quant whose estimated per-GPU weights fit the reserve. */
  recommended: boolean;
}

export const FIT_LABEL: Record<FitVerdict, string> = {
  full: "Weights fit · runtime unverified",
  partial: "Partial offload likely",
  over: "Exceeds free GPU memory",
  unverified: "Fit unverified",
};

export const FIT_TONE: Record<FitVerdict, "green" | "amber" | "red"> = {
  full: "amber",
  partial: "amber",
  over: "red",
  unverified: "amber",
};

/**
 * How this file lands on this machine.
 *
 * The per-GPU form reserves runtime space on each card. Even a weight fit is
 * not a load guarantee because the exact context and runtime allocations vary.
 */
export function fitVerdict(
  sizeBytes: number,
  gpusOrTotalMb: ModelGpuInfo[] | number,
  tensorSplit?: number[] | null,
  additionalBytes = 0,
  configuredReserveMiB = 2048,
): FitVerdict {
  // Keep the numeric form for existing callers that only have an aggregate.
  if (typeof gpusOrTotalMb === "number") {
    const vramBytes = gpusOrTotalMb * 1024 * 1024;
    if (vramBytes <= 0 || sizeBytes <= 0) return "partial";
    if (sizeBytes + additionalBytes + OFFLOAD_HEADROOM_BYTES <= vramBytes) return "full";
    return sizeBytes + additionalBytes <= vramBytes * 2 ? "partial" : "over";
  }
  if (sizeBytes <= 0 || gpusOrTotalMb.length === 0) return "unverified";

  const gpus = gpusOrTotalMb;
  const totalPhysicalMb = gpus.reduce((sum, gpu) => sum + gpu.vramTotalMb, 0);
  if (totalPhysicalMb <= 0) return "unverified";
  const split = tensorSplit?.length === gpus.length && tensorSplit.some((weight) => weight > 0)
    ? tensorSplit.map((weight) => Math.max(0, Number(weight) || 0))
    : gpus.map((gpu) => gpu.vramTotalMb);
  const splitTotal = split.reduce((sum, weight) => sum + weight, 0);
  const projectedBytes = sizeBytes + additionalBytes;
  const reserveMiB = Number.isFinite(configuredReserveMiB) ? configuredReserveMiB : 1024;
  const reserveBytes = configuredReserveMiB === 0 ? 0 : Math.max(2048, reserveMiB) * 1024 * 1024;
  const freeBytes = gpus.map((gpu) => {
    const freeMb = gpu.vramFreeMb || Math.max(0, gpu.vramTotalMb - gpu.vramUsedMb);
    return freeMb * 1024 * 1024;
  });
  if (projectedBytes > freeBytes.reduce((sum, bytes) => sum + bytes, 0)) return "over";

  const weightsFitPerGpu = gpus.every((gpu, index) => {
    const share = splitTotal > 0 ? split[index] / splitTotal : gpu.vramTotalMb / totalPhysicalMb;
    const reserveAdjustedFree = Math.max(0, freeBytes[index] - reserveBytes);
    return projectedBytes * share <= reserveAdjustedFree;
  });
  return weightsFitPerGpu ? "full" : "partial";
}

/** The quants a person can pick, with an identified likely fit recommended. */
export function quantChoices(
  files: ExplorerGgufFile[],
  gpusOrTotalMb: ModelGpuInfo[] | number,
  tensorSplit?: number[] | null,
  additionalBytes = 0,
  configuredReserveMiB = 2048,
): QuantChoice[] {
  const weights = files.filter((file) => file.role === "weights");
  const choices = weights.map((file) => ({
    file,
    verdict: fitVerdict(file.sizeBytes, gpusOrTotalMb, tensorSplit, additionalBytes, configuredReserveMiB),
    recommended: false,
  }));
  // Prefer the largest weights estimate with per-GPU reserve. Runtime fit stays
  // explicitly unverified until the model is actually loaded.
  let best: QuantChoice | undefined;
  for (const choice of choices) {
    if (choice.verdict !== "full" || choice.file.quantization === "GGUF") continue;
    if (!best || choice.file.sizeBytes > best.file.sizeBytes) best = choice;
  }
  if (best) best.recommended = true;
  return choices;
}

/** Every GGUF group is downloadable, but only main weights are eligible for
 * standalone fit estimates and recommendations. */
export function downloadChoices(
  files: ExplorerGgufFile[],
  gpusOrTotalMb: ModelGpuInfo[] | number,
  tensorSplit?: number[] | null,
  additionalBytes = 0,
  configuredReserveMiB = 2048,
): QuantChoice[] {
  return [
    ...quantChoices(files, gpusOrTotalMb, tensorSplit, additionalBytes, configuredReserveMiB),
    ...files.filter((file) => file.role !== "weights").map((file): QuantChoice => ({
      file, verdict: "unverified", recommended: false,
    })),
  ];
}

/**
 * The projector to bring along.
 *
 * A vision model without its projector loads, answers, and cannot see — the
 * failure is silent, which is the worst kind. F16 is the convention; F32 is
 * twice the size for accuracy no one asked for at inference time.
 */
export function projectorFor(files: ExplorerGgufFile[]): ExplorerGgufFile | null {
  const projectors = files.filter((file) => file.role === "projector");
  if (projectors.length === 0) return null;
  const preferred = ["F16", "BF16"];
  for (const quant of preferred) {
    const match = projectors.find((file) => file.quantization.toUpperCase() === quant);
    if (match) return match;
  }
  return projectors.reduce((smallest, file) =>
    file.sizeBytes > 0 && file.sizeBytes < smallest.sizeBytes ? file : smallest,
  );
}

/**
 * Every download one choice implies.
 *
 * A split quant is five files and a vision model is one more; the download
 * queue takes them one at a time, so the choice fans out here rather than
 * pretending a 200 GB model arrives in a single request.
 */
export function downloadJobsFor(
  model: HuggingFaceExplorerResult,
  choice: ExplorerGgufFile,
  projector: ExplorerGgufFile | null,
): ModelDownloadRequest[] {
  const files = [choice, ...(choice.role === "weights" && projector ? [projector] : [])];
  return files.flatMap((file) =>
    (file.parts.length > 0 ? file.parts : [file.path]).map((path, _index, all) => ({
      downloadId: `${model.id}:${path}`,
      hfRepo: model.hfRepo,
      modelName: model.name,
      quantization: file.quantization,
      filename: path,
      // Only a single-part file can claim the group's size as its own.
      sizeBytes: all.length === 1 ? file.sizeBytes : null,
    })),
  );
}

export type ExplorerSort = "relevance" | "downloads" | "recent";

export const EXPLORER_SORT_LABELS: Record<ExplorerSort, string> = {
  relevance: "Best match",
  downloads: "Most downloaded",
  recent: "Recently updated",
};

/** Relevance is the order the hub returned, so it is the one we leave alone. */
export function sortResults(
  results: HuggingFaceExplorerResult[],
  sort: ExplorerSort,
): HuggingFaceExplorerResult[] {
  if (sort === "relevance") return results;
  const sorted = [...results];
  if (sort === "downloads") {
    sorted.sort((left, right) => right.downloads - left.downloads);
  } else {
    sorted.sort((left, right) => (right.updatedAt ?? "").localeCompare(left.updatedAt ?? ""));
  }
  return sorted;
}

/** 872724 → "872K". Hub counts are scale, not accounting. */
export function formatCompact(value: number): string {
  if (!Number.isFinite(value) || value <= 0) return "0";
  if (value < 1000) return String(Math.round(value));
  if (value < 1_000_000) return `${Math.round(value / 1000)}K`;
  const millions = value / 1_000_000;
  return millions < 10 ? `${millions.toFixed(1)}M` : `${Math.round(millions)}M`;
}

/** 30_500_000_000 → "30B", read from the header rather than the file name. */
export function formatParams(parameters: number | null | undefined): string | null {
  if (!parameters || parameters <= 0) return null;
  if (parameters >= 1e12) return `${(parameters / 1e12).toFixed(1)}T`;
  if (parameters >= 1e9) {
    const billions = parameters / 1e9;
    return `${billions >= 10 ? Math.round(billions) : billions.toFixed(1)}B`;
  }
  return `${Math.max(1, Math.round(parameters / 1e6))}M`;
}

/** 262144 → "256K context". */
export function formatContext(tokens: number | null | undefined): string | null {
  if (!tokens || tokens <= 0) return null;
  if (tokens >= 1_000_000) {
    const millions = tokens / 1_048_576;
    return `${Number.isInteger(millions) ? millions : millions.toFixed(1)}M`;
  }
  if (tokens >= 1024) return `${Math.round(tokens / 1024)}K`;
  return String(tokens);
}

/** "4 days ago". Recency is the only freshness signal a repo listing carries. */
export function relativeTime(iso: string | null | undefined, now = Date.now()): string | null {
  if (!iso) return null;
  const then = Date.parse(iso);
  if (!Number.isFinite(then)) return null;
  const days = Math.floor((now - then) / 86_400_000);
  if (days < 0) return "just now";
  if (days === 0) return "today";
  if (days === 1) return "1 day ago";
  if (days < 30) return `${days} days ago`;
  const months = Math.floor(days / 30);
  if (months < 12) return months === 1 ? "1 month ago" : `${months} months ago`;
  const years = Math.floor(days / 365);
  return years === 1 ? "1 year ago" : `${years} years ago`;
}
