// Curated per-model reasoning-effort catalog — the frontend mirror of
// `reasoning_efforts_for_model` in src-tauri/src/inference.rs, which is the
// authority for what actually goes on the wire. Keep the two in sync.
//
// Static fallback for providers/catalog rows that do not report capability.
// Subscription routes prefer the connected account's live model metadata.
// Sources checked 2026-09-05:
// - GPT-6 Astra: low|medium|high|xhigh|max, default low. GPT-5.6 API models:
//   none|low|medium|high|xhigh|max. GPT-5.5 API: none through xhigh. Codex
//   `ultra` is orchestration, not a plain reasoning value, so it is filtered.
// - xAI: Grok 4.6 accepts low|medium|high|xhigh (default high); Grok 4.5
//   accepts low|medium|high; Grok multi-agent also exposes xhigh.
// - Anthropic effort docs (output_config.effort): low|medium|high|xhigh|max,
//   default high; the full scale on Opus 5/Fable 5/Mythos/Opus 4.8/Opus
//   4.7/Sonnet 5; max not on Opus 4.5; Haiku models don't support effort.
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
  if (id.startsWith("gpt-6-astra")) return ["low", "medium", "high", "xhigh", "max"];
  if (id.startsWith("gpt-6-sol") || id.startsWith("gpt-6-luna")) return ["none", "low", "medium", "high", "xhigh", "max"];
  if (id.startsWith("gpt-5.6")) return ["none", "low", "medium", "high", "xhigh", "max"];
  if (id.startsWith("gpt-5.5")) return ["none", "low", "medium", "high", "xhigh"];
  if (id.startsWith("gpt-5") || id.startsWith("o1") || id.startsWith("o3") || id.startsWith("o4")) {
    return ["low", "medium", "high"];
  }
  if (id.startsWith("grok-4.20-multi-agent")) return ["low", "medium", "high", "xhigh"];
  if (id.startsWith("grok-4.7") || id.startsWith("grok-4.6")) return ["low", "medium", "high", "xhigh"];
  if (id.startsWith("grok")) return ["low", "medium", "high"];
  if (
    id.startsWith("claude-opus-5") ||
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
  if (id.startsWith("gemini-3.8")) return ["low", "medium", "high"];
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
  if (id.startsWith("gpt-6-astra")) return "low";
  if (id.startsWith("claude-opus-5-5") || id.startsWith("gemini-3.8") || id.startsWith("gemini-3.5-flash")) return "medium";
  if (id.startsWith("grok") || id.startsWith("claude") || id.startsWith("gemini")) return "high";
  return "medium";
}

// Efforts the picker offers for an active route. Subscription and API-key
// routes (OpenAI reasoning_effort, Anthropic output_config.effort, Gemini
// thinkingLevel) are per-model; OpenRouter normalizes the unified reasoning
// object across vendors, so it gets a generic set — narrowed to the model's
// own catalog-recorded levels when the model cache has them. Some OpenRouter
// providers reject an unsupported level with an opaque HTTP 400, so the picker
// must only offer what the model honors. Local models are handled separately
// through LocalReasoningCapability (from the loaded template), not through
// this catalog.
//
// Custom providers state their reasoning metadata outright: an explicit
// `supportedEfforts` set (even an empty one) wins over name inference, so a
// `custom:…` reference always offers exactly what the profile declares.
export function reasoningEffortsForRoute(
  route: string,
  providerId: string,
  modelId: string,
  supportedEfforts?: string[] | null,
): string[] {
  if (route === "subscription") {
    if (providerId === "cline-pass" && supportedEfforts) {
      if (supportedEfforts.includes("on") && supportedEfforts.every((effort) => effort === "off" || effort === "on")) {
        return ["none", "low", "medium", "high", "xhigh"];
      }
      return [...new Set(supportedEfforts)]
        .map((effort) => effort === "off" ? "none" : effort)
        .filter((effort) => Object.prototype.hasOwnProperty.call(REASONING_EFFORT_LABELS, effort))
        .sort((left, right) => effortRank(left) - effortRank(right));
    }
    const recorded = recordedEffortsInVocabulary(supportedEfforts);
    return recorded.length > 0 ? recorded : reasoningEffortsForModel(modelId);
  }
  if (route === "frontier") {
    // An explicit empty set is "no control" — it must not fall through to a
    // generic or inferred set.
    if (supportedEfforts?.length === 0) return [];
    if (providerId === "openrouter") {
      // A provider-recorded set is reduced to labelable values, sorted low →
      // high; nothing usable falls back to the generic OpenRouter set.
      const recorded = recordedEffortsInVocabulary(supportedEfforts);
      return recorded.length > 0 ? recorded : ["low", "medium", "high", "xhigh"];
    }
    // Custom profiles and NVIDIA use their explicit per-model metadata;
    // the other built-ins retain their model-family catalog.
    if (supportedEfforts && (providerId.startsWith("custom") || providerId === "nvidia")) return [...supportedEfforts];
    return reasoningEffortsForModel(modelId);
  }
  return [];
}

/** Vocabulary rank used both to sort a recorded effort set for display and to
 *  snap an unsupported selection onto the nearest honored level (the same
 *  clamp the backend wire path applies). Unknown strings rank last (-1), and
 *  the clamp treats a request outside the vocabulary as unsatisfiable. */
function effortRank(effort: string): number {
  const order: ReasoningEffort[] = ["none", "minimal", "low", "medium", "high", "xhigh", "max"];
  return order.indexOf(effort as ReasoningEffort);
}

/** A provider-recorded effort set reduced to values this UI can label, sorted
 *  low → high. Empty when nothing was recorded or nothing is usable. */
function recordedEffortsInVocabulary(supportedEfforts?: string[] | null): ReasoningEffort[] {
  if (!supportedEfforts?.length) return [];
  return supportedEfforts
    .filter((effort): effort is ReasoningEffort =>
      Object.prototype.hasOwnProperty.call(REASONING_EFFORT_LABELS, effort),
    )
    .sort((left, right) => effortRank(left) - effortRank(right));
}

/**
 * The effort the wire would actually carry for a requested selection against a
 * recorded supported set: the request when honored, otherwise the nearest
 * recorded level with ties rounding UP (medium between low and high lands on
 * high — a reasoning model loses less to over-thinking than to
 * under-thinking). Mirrors `clamped_reasoning_effort` in
 * src-tauri/src/inference.rs; keep the two in sync.
 */
export function clampReasoningEffortToSupported(
  requested: string,
  supported: ReadonlyArray<string>,
): string | null {
  if (supported.length === 0) return null;
  if (supported.includes(requested)) return requested;
  const requestedRank = effortRank(requested);
  // A request outside the effort vocabulary has nothing sane to snap to.
  if (requestedRank === -1) return null;
  let best: string | null = null;
  let bestDistance = Number.POSITIVE_INFINITY;
  let bestRank = Number.NEGATIVE_INFINITY;
  for (const candidate of supported) {
    const rank = effortRank(candidate);
    const distance = Math.abs(rank - requestedRank);
    if (distance < bestDistance || (distance === bestDistance && rank > bestRank)) {
      best = candidate;
      bestDistance = distance;
      bestRank = rank;
    }
  }
  return best;
}

// The effort the pill displays: the stored role preference when the model
// supports it, otherwise the model's default (what the backend would send).
// When neither applies — e.g. an OpenRouter model whose provider records its
// own effort set that excludes both — mirror the wire's nearest-level clamp
// (the stored selection, or the medium default a new session would send)
// rather than pretending the first entry was chosen.
//
// Arbitrary strings survive here on purpose: a custom model whose configured
// default or stored selection is not in the built-in vocabulary still resolves
// to exactly that value, matching what the backend's configured wire path
// sends.
export function displayReasoningEffort(
  efforts: string[],
  stored: string | undefined,
  modelId: string,
  catalogDefault?: string | null,
): string {
  if (stored && efforts.includes(stored)) return stored;
  // Preserve the disabled choice from older Cline On/Off catalogs.
  if (stored === "off" && efforts.includes("none")) return "none";
  // An explicit catalog default wins when it is offered and valid, whatever
  // vocabulary it comes from; the built-in label check only gates the
  // name-inferred defaults that follow.
  const catalogFallback = catalogDefault && efforts.includes(catalogDefault) ? catalogDefault : null;
  const fallback = catalogFallback ?? defaultReasoningEffortForModel(modelId);
  if (efforts.includes(fallback)) return fallback;
  const clamped = clampReasoningEffortToSupported(stored ?? fallback, efforts);
  return clamped ?? efforts[0] ?? "medium";
}

// ---------------------------------------------------------------------------
// Local llama.cpp models
//
// Local capabilities are NOT part of the hand-maintained frontier catalog
// above: they come from the loaded model's own chat template, analyzed by the
// backend (reasoning_template.rs) and reported per role on InferenceStatus.
// Native effort levels and boolean thinking are different capabilities and
// keep different choice vocabularies; a model with no provable control gets
// no selector at all.
// ---------------------------------------------------------------------------

/**
 * Choice values for boolean-thinking templates. Deliberately outside the
 * frontier `ReasoningEffort` vocabulary so an On/Off selection can never be
 * mistaken for an effort level when a session switches between incompatible
 * models.
 */
export const LOCAL_REASONING_ON = "on";
export const LOCAL_REASONING_OFF = "off";

/**
 * Capability of one loaded local model, mirrored from the backend status.
 * Boolean thinking and native effort are INDEPENDENT capabilities — a modern
 * model (Qwen3.8-style) can expose both at once — so this is a composition,
 * not an either/or enum.
 */
export interface LocalReasoningCapability {
  /** Boolean thinking control (e.g. Qwen's `enable_thinking`), when present. */
  thinkingToggle?: { kwarg: string } | null;
  /** Native effort control with runtime-validated values, when present. */
  effort?: {
    kwarg: string;
    /** Values the loaded llama.cpp runtime/template actually accepted. */
    values: string[];
    /** Proven template default (`reasoning_effort | default('xhigh')`), or
     *  null when unknown. Never guessed from the value list. */
    defaultValue: string | null;
  } | null;
}

/** The exact choices one local capability exposes — nothing invented.
 *  Combined toggle+effort: Off, then the validated levels (each level implies
 *  thinking on). Toggle-only: Off / On. Effort-only: just its values. */
export function localReasoningChoices(capability: LocalReasoningCapability): string[] {
  const choices: string[] = [];
  if (capability.thinkingToggle) choices.push(LOCAL_REASONING_OFF);
  if (capability.effort?.values.length) choices.push(...capability.effort.values);
  else if (capability.thinkingToggle) choices.push(LOCAL_REASONING_ON);
  return choices;
}

export function localReasoningLabel(value: string): string {
  if (value === LOCAL_REASONING_ON) return "On";
  if (value === LOCAL_REASONING_OFF) return "Off";
  return (
    REASONING_EFFORT_LABELS[value as ReasoningEffort] ??
    (value.charAt(0).toUpperCase() + value.slice(1))
  );
}

export function reasoningEffortLabel(value: string, providerId: string): string {
  return providerId === "cline-pass" && value === "xhigh" ? "Extra" : localReasoningLabel(value);
}

/**
 * The choice the pill displays for a local model — the mirror of the backend's
 * wire resolution: a valid stored selection wins; otherwise the model's PROVEN
 * template default; otherwise a pure UI fallback so the pill still has a label
 * (the backend sends nothing in that case and the template default rules — the
 * fallback is never mistaken for the model's default).
 */
export function displayLocalReasoningChoice(
  capability: LocalReasoningCapability,
  stored: string | null | undefined,
): string {
  const choices = localReasoningChoices(capability);
  if (stored && choices.includes(stored)) return stored;
  const provenDefault = capability.effort?.defaultValue;
  if (provenDefault && choices.includes(provenDefault)) return provenDefault;
  if (!capability.effort?.values.length && capability.thinkingToggle) return LOCAL_REASONING_ON;
  return choices.find((choice) => choice !== LOCAL_REASONING_OFF) ?? LOCAL_REASONING_OFF;
}
