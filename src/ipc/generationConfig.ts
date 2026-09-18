import { invoke } from "../diagnostics/transitionInstrumentation";

/**
 * WS8 continuity-anchor tier. Controls how often Code Dweller pauses long
 * tool loops to synthesize a progress anchor. "balanced" is the default and
 * is what any missing/legacy persisted setting resolves to on the backend.
 */
export type ContinuityTier = "aggressive" | "balanced" | "light" | "off";

export const CONTINUITY_TIER_DEFAULT: ContinuityTier = "balanced";

export const CONTINUITY_TIER_COPY: Record<ContinuityTier, { label: string; description: string }> = {
  aggressive: {
    label: "Aggressive",
    description:
      "Maximum continuity protection for weaker models and high-risk long tasks. Highest model-call overhead.",
  },
  balanced: {
    label: "Balanced",
    description: "Protects long tasks while reducing unnecessary synthesis passes. Recommended.",
  },
  light: {
    label: "Light",
    description: "Minimal intervention for capable models and straightforward workflows.",
  },
  off: {
    label: "Off",
    description: "Disables periodic continuity anchors. Fastest, but long tasks may lose state or repeat work.",
  },
};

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
  /** Spec §6.4. Orthogonal to `continuityTier`, deliberately: the tier sets
   *  how often synthesis runs, this sets what the transcript carries. */
  keepFullToolTranscript: boolean;
  /** Experimental Â§4 replace mode. Validated syntheses replace all covered
   *  complete tool pairs, or none; default false preserves append-only mode. */
  toolCallCompaction: boolean;
  /** Per-request llama.cpp thinking-token budget for local models
   *  (`thinking_budget_tokens`). null = Auto (field omitted; server default),
   *  positive = token cap, -1 = explicit unlimited. 0 is not a representable
   *  choice — reasoning on/off belongs to the composer reasoning control. */
  reasoningBudget: number | null;
}

/** Help text for the two continuity controls. The unchecked state must not
 *  read as "discard evidence" — that is the one way this control can mislead,
 *  and the §6.4 floor is that provenance is never something a user can switch
 *  off by reaching for a speed setting. */
export const CONTINUITY_HELP = {
  tier:
    "Continuity checkpoints — how often Code Dweller summarizes investigation progress: what was tried, what was ruled out, what to do next. This does not control whether tool evidence stays retrievable.",
  transcriptUnchecked:
    "All routes use a compact, addressable index: synthesis anchors summarize each work segment, and every full output stays durably stored and retrievable by tool-call ID. Oversized tool results in active context are pruned to a bounded head and tail.",
  transcriptChecked:
    "Keeps exact tool calls and results in active history while context policy permits, replayed on later turns. Uses significantly more context and may trigger compaction sooner. Evidence stays indexed and retrievable either way.",
  toolCallCompaction:
    "At each checkpoint, replaces completed tool-call pairs with the synthesis summary instead of appending. On local routes checkpoints run on a call cadence; on frontier routes they fire only under context pressure, so mid-turn rewrites stay rare and prompt-cache reuse survives.",
  toolCallCompactionDisabled:
    "Requires continuity checkpoints. Your last choice is remembered and becomes active again when checkpoints are turned back on.",
} as const;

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
    toolCallCompaction: false,
    reasoningBudget: null,
  };
}

export async function loadGenerationConfig(): Promise<GenerationConfig> {
  return invoke<GenerationConfig>("load_generation_config");
}

export async function saveGenerationConfig(config: GenerationConfig): Promise<GenerationConfig> {
  return invoke<GenerationConfig>("save_generation_config", { config });
}
