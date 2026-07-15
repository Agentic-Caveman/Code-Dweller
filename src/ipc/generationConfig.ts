import { invoke } from "../diagnostics/transitionInstrumentation";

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
  };
}

export async function loadGenerationConfig(): Promise<GenerationConfig> {
  return invoke<GenerationConfig>("load_generation_config");
}

export async function saveGenerationConfig(config: GenerationConfig): Promise<GenerationConfig> {
  return invoke<GenerationConfig>("save_generation_config", { config });
}
