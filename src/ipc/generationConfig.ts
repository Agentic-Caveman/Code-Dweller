import { invoke } from "../diagnostics/transitionInstrumentation";

/** Legacy persisted tier vocabulary. Local and Frontier now derive their
 * active presets from explicit policy fields; this remains for compatibility
 * with existing generation-config files. */
export type ContinuityTier = "aggressive" | "balanced" | "light" | "off";

export const CONTINUITY_TIER_DEFAULT: ContinuityTier = "balanced";

export interface GenerationConfig {
  temperature: number;
  /** 0 = auto (follow context window). Positive = user-set. */
  maxTokens: number;
  topK: number;
  topP: number;
  minP: number;
  repeatPenalty: number;
  presencePenalty: number;
  stop: string[];
  continuityTier: ContinuityTier;
  /** Local transcript retention policy. */
  keepFullToolTranscript: boolean;
  /** Local same-turn tool-call compaction policy. */
  toolCallCompaction: boolean;
  /** Local periodic synthesis can trigger on either context growth or tool-call
   * cadence. The two cadence toggles are independently editable; the preset is
   * derived from the complete Local policy. */
  localPeriodicSynthesis: boolean;
  localPeriodicContextEnabled: boolean;
  localPeriodicContextPercent: number;
  localPeriodicToolCallsEnabled: boolean;
  localPeriodicToolCalls: number;
  /** Frontier policy is independent of Local continuity. The preset shown in
   *  MCC is derived from these three editable values so any manual override
   *  naturally becomes Custom. */
  frontierKeepFullToolTranscript: boolean;
  frontierPeriodicSynthesis: boolean;
  frontierToolCallCompaction: boolean;
  /** Per-request llama.cpp thinking-token budget for local models
   *  (`thinking_budget_tokens`). null = Auto (field omitted; server default),
   *  positive = token cap, -1 = explicit unlimited. 0 is not a representable
   *  choice — reasoning on/off belongs to the composer reasoning control. */
  reasoningBudget: number | null;
}

export function defaultGenerationConfig(): GenerationConfig {
  return {
    temperature: 0.7,
    maxTokens: 0,
    topK: 40,
    topP: 0.95,
    minP: 0.05,
    repeatPenalty: 1.1,
    presencePenalty: 0,
    stop: [],
    continuityTier: CONTINUITY_TIER_DEFAULT,
    keepFullToolTranscript: false,
    toolCallCompaction: true,
    localPeriodicSynthesis: true,
    localPeriodicContextEnabled: true,
    localPeriodicContextPercent: 25,
    localPeriodicToolCallsEnabled: true,
    localPeriodicToolCalls: 24,
    frontierKeepFullToolTranscript: false,
    frontierPeriodicSynthesis: true,
    frontierToolCallCompaction: true,
    reasoningBudget: null,
  };
}

export async function loadGenerationConfig(): Promise<GenerationConfig> {
  return invoke<GenerationConfig>("load_generation_config");
}

export async function saveGenerationConfig(config: GenerationConfig): Promise<GenerationConfig> {
  return invoke<GenerationConfig>("save_generation_config", { config });
}
