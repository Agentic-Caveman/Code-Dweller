import type { ModelProfile } from "../ipc/sidecar";
export { resolveKvContext, type KvMode, type ResolvedKvContext } from "./vramModel";

export function effectiveAdaptiveRamMode(profile: ModelProfile): NonNullable<ModelProfile["adaptiveRamMode"]> {
  if (profile.gpuLayersMode !== "adaptive" || profile.adaptiveRamOffload !== true) return "off";
  return profile.adaptiveRamMode ?? "balanced";
}

export function effectiveSplitMode(profile: ModelProfile): NonNullable<ModelProfile["splitMode"]> {
  return profile.gpuLayersMode === "adaptive" ? "layer" : profile.splitMode ?? "layer";
}

export function disabledSplitModes(profile: ModelProfile): readonly string[] {
  return profile.gpuLayersMode === "adaptive" ? ["row", "tensor", "none"] : [];
}

export const localMccLayoutSections = [
  "vram",
  "gpu-offload",
  "context-window",
  "placement",
  "generation",
  "advanced-settings",
] as const;

export type AdvancedSettingProfileKey = keyof Pick<
  ModelProfile,
  | "parallel"
  | "specType"
  | "specDraftNMax"
  | "batchSize"
  | "ubatchSize"
  | "threads"
  | "seed"
  | "embeddingMode"
  | "mmap"
  | "mlock"
>;

export interface AdvancedSettingDefinition {
  profileKey: AdvancedSettingProfileKey;
}

export interface AdvancedSettingSection {
  id: "performance" | "compute" | "memory";
  settings: AdvancedSettingDefinition[];
}

export const advancedSettingSections: AdvancedSettingSection[] = [
  {
    id: "performance",
    settings: [
      { profileKey: "parallel" },
      { profileKey: "specType" },
      { profileKey: "specDraftNMax" },
      { profileKey: "batchSize" },
      { profileKey: "ubatchSize" },
    ],
  },
  {
    id: "compute",
    settings: [
      { profileKey: "threads" },
      { profileKey: "seed" },
      { profileKey: "embeddingMode" },
    ],
  },
  {
    id: "memory",
    settings: [
      { profileKey: "mmap" },
      { profileKey: "mlock" },
    ],
  },
];

export const SPEC_TYPE_OPTIONS = ["disabled", "draft-simple", "draft-mtp", "draft-dflash", "draft-dspark", "ngram-mod"] as const;

/** The types that can actually be selected. "disabled" is not one of them --
 *  it is the empty selection, so it cannot be combined with anything. */
export const SPEC_TYPE_SELECTABLE = ["draft-simple", "draft-mtp", "draft-dflash", "draft-dspark", "ngram-mod"] as const;

export const SPEC_TYPE_LABELS: Record<string, string> = {
  "draft-simple": "Draft Simple",
  "draft-mtp": "Draft MTP",
  "draft-dflash": "Draft DFlash",
  "draft-dspark": "Draft DSpark",
  // Proposes from ngrams already in the context, so it needs no draft model
  // and ignores the draft-n-max knob the four draft types share.
  "ngram-mod": "Ngram Mod",
};

/** The one spec type tuned by its own window rather than by a draft model. */
export const SPEC_TYPE_NGRAM_MOD = "ngram-mod";

/** llama.cpp's own defaults for the ngram-mod window (common/common.h), shown
 *  as placeholders so an untouched field reads as "upstream's default" rather
 *  than as a number this app chose. `--spec-default` sets these same three. */
export const SPEC_NGRAM_MOD_DEFAULTS = { nMatch: 24, nMin: 48, nMax: 64 } as const;

/** llama.cpp takes `--spec-type` as a comma-separated list and APPENDS each one
 *  (common/arg.cpp: `params.speculative.types.insert(...)`), so several
 *  implementations run together. It is also the single argument exempted from
 *  the "specified multiple times" deprecation warning.
 *
 *  Stored as that same comma-separated string rather than an array, so existing
 *  saved profiles holding a bare "draft-mtp" keep working with no migration. */
export function parseSpecTypes(value: string | null | undefined): string[] {
  if (!value) return [];
  const allowed = SPEC_TYPE_SELECTABLE as readonly string[];
  const seen = new Set<string>();
  return value
    .split(",")
    .map((part) => part.trim())
    .filter((part) => allowed.includes(part) && !seen.has(part) && seen.add(part));
}

/** Serializes back to storage. Empty selection is "disabled", not "", so the
 *  stored value stays a meaningful state rather than an absent one. */
export function serializeSpecTypes(types: readonly string[]): string {
  const allowed = SPEC_TYPE_SELECTABLE as readonly string[];
  const ordered = allowed.filter((t) => types.includes(t));
  return ordered.length ? ordered.join(",") : "disabled";
}
export const MIN_SPEC_DRAFT_N_MAX = 1;
export const MAX_SPEC_DRAFT_N_MAX = 20;

export function normalizeOptionalInteger(value: number, min?: number, max?: number): number | undefined {
  if (!Number.isFinite(value)) return undefined;
  const floored = Math.floor(value);
  if (min !== undefined && floored < min) return min;
  if (max !== undefined && floored > max) return max;
  return floored;
}

export function normalizeSpecDraftNMax(value: number): number {
  return Math.min(MAX_SPEC_DRAFT_N_MAX, Math.max(MIN_SPEC_DRAFT_N_MAX, Math.floor(Number.isFinite(value) ? value : 2)));
}
