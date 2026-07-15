// Curated per-model reasoning-effort catalog — the frontend mirror of
// `reasoning_efforts_for_model` in src-tauri/src/inference.rs, which is the
// authority for what actually goes on the wire. Keep the two in sync.
//
// There is no discovery API for this: providers document supported values per
// model, so the table is maintained by hand. Sources (checked 2026-07-10):
// - OpenAI reasoning guide + GPT-5.6 model pages: none|low|medium|high|xhigh|max
//   ("minimal" was dropped in 5.6; "none" genuinely disables reasoning;
//   default medium). The Codex app's Light/Medium/High/Extra High labels map
//   to low/medium/high/xhigh; its "Ultra" is app-side sub-agent orchestration,
//   not an API value, so it has no equivalent here.
// - xAI reasoning docs: grok-4.5 accepts low|medium|high (default high,
//   reasoning cannot be disabled — hence no "none"); grok-4.20-multi-agent
//   accepts low|medium|high|xhigh, where effort scales how many agents
//   collaborate rather than thinking depth.
// - Anthropic effort docs (output_config.effort): low|medium|high|xhigh|max,
//   default high; xhigh on Fable 5/Mythos/Opus 4.8/Opus 4.7/Sonnet 5; max not
//   on Opus 4.5; Haiku models don't support effort.
// - Gemini thinking docs (generationConfig.thinkingLevel): minimal|low|medium|
//   high on 3.5/3-flash, low|high on 3-pro, low|medium|high on 2.5 models.
// An empty list means the model has no reasoning control: the pickers hide
// and the backend omits the field.

export type ReasoningEffort = "none" | "minimal" | "low" | "medium" | "high" | "xhigh" | "max";

export const REASONING_EFFORT_LABELS: Record<ReasoningEffort, string> = {
  none: "None",
  minimal: "Minimal",
  low: "Low",
  medium: "Medium",
  high: "High",
  xhigh: "xHigh",
  max: "Max",
};

/** Exact match for xAI Grok CLI-proxy model IDs (basename after provider path). */
function isXaiGrokCliProxyModel(modelId: string): boolean {
  const slash = modelId.lastIndexOf("/");
  const normalized = (slash >= 0 ? modelId.slice(slash + 1) : modelId).toLowerCase();
  return normalized === "grok-build" || normalized === "grok-composer-2.5-fast";
}

export function reasoningEffortsForModel(modelId: string): ReasoningEffort[] {
  const id = modelId.toLowerCase();
  if (id.includes("non-reasoning")) return [];
  // CLI-proxy models have no reasoning control — check before generic Grok family.
  if (isXaiGrokCliProxyModel(modelId)) return [];
  if (id.startsWith("gpt-5.6")) return ["none", "low", "medium", "high", "xhigh", "max"];
  if (id.startsWith("gpt-5.5")) return ["low", "medium", "high", "xhigh"];
  if (id.startsWith("gpt-5") || id.startsWith("o1") || id.startsWith("o3") || id.startsWith("o4")) {
    return ["low", "medium", "high"];
  }
  if (id.startsWith("grok-4.20-multi-agent")) return ["low", "medium", "high", "xhigh"];
  if (id.startsWith("grok")) return ["low", "medium", "high"];
  if (
    id.startsWith("claude-fable-5") ||
    id.startsWith("claude-mythos") ||
    id.startsWith("claude-opus-4-8") ||
    id.startsWith("claude-opus-4-7") ||
    id.startsWith("claude-sonnet-5")
  ) {
    return ["low", "medium", "high", "xhigh", "max"];
  }
  if (id.startsWith("claude-opus-4-6") || id.startsWith("claude-sonnet-4-6")) {
    return ["low", "medium", "high", "max"];
  }
  if (id.startsWith("claude-opus-4-5")) return ["low", "medium", "high"];
  if (id.startsWith("gemini-3-pro")) return ["low", "high"];
  if (id.startsWith("gemini-3.5") || id.startsWith("gemini-3")) {
    return ["minimal", "low", "medium", "high"];
  }
  if (id.startsWith("gemini-2.5")) return ["low", "medium", "high"];
  return [];
}

// The provider's documented default, used when the stored role preference
// isn't valid for the model currently serving that role (matches the
// backend's clamp in wire_reasoning_effort). xAI/Anthropic/Gemini default
// high — except gemini-3.5-flash (medium) — while OpenAI defaults medium.
export function defaultReasoningEffortForModel(modelId: string): ReasoningEffort {
  const id = modelId.toLowerCase();
  if (id.startsWith("gemini-3.5-flash")) return "medium";
  if (id.startsWith("grok") || id.startsWith("claude") || id.startsWith("gemini")) return "high";
  return "medium";
}

// Efforts the picker offers for an active route. Subscription and API-key
// routes (OpenAI reasoning_effort, Anthropic output_config.effort, Gemini
// thinkingLevel) are per-model; OpenRouter normalizes the unified reasoning
// object across vendors, so it gets a generic set; local models have no
// reasoning control.
export function reasoningEffortsForRoute(
  route: string,
  providerId: string,
  modelId: string,
): ReasoningEffort[] {
  if (route === "subscription") return reasoningEffortsForModel(modelId);
  if (route === "frontier") {
    if (providerId === "openrouter") return ["low", "medium", "high", "xhigh"];
    return reasoningEffortsForModel(modelId);
  }
  return [];
}

// The effort the pill displays: the stored role preference when the model
// supports it, otherwise the model's default (what the backend would send).
export function displayReasoningEffort(
  efforts: ReasoningEffort[],
  stored: string | undefined,
  modelId: string,
): ReasoningEffort {
  if (stored && (efforts as string[]).includes(stored)) return stored as ReasoningEffort;
  const fallback = defaultReasoningEffortForModel(modelId);
  return (efforts as string[]).includes(fallback) ? fallback : (efforts[0] ?? "medium");
}
