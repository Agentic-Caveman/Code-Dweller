import type { ModelProfile } from "../ipc/sidecar";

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

export const SPEC_TYPE_OPTIONS = ["disabled", "draft-simple", "draft-mtp"] as const;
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
