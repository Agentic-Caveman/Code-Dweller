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

export type ReasoningCapabilityState = "unknown" | "unsupported" | "supported";

export interface ReasoningCapability {
  state: ReasoningCapabilityState;
  /** The provider's exact option values, in the exact order received. */
  options: string[];
}

/** Missing/null metadata means discovery is unknown; only a reported empty
 * list means the backend explicitly knows the model has no reasoning control. */
export function reasoningCapability(supportedEfforts?: readonly string[] | null): ReasoningCapability {
  if (supportedEfforts == null) return { state: "unknown", options: [] };
  if (supportedEfforts.length === 0) return { state: "unsupported", options: [] };
  return { state: "supported", options: [...supportedEfforts] };
}

/** Route options are exclusively backend/provider metadata. There is no
 * model-name inference and no generic route-wide fallback. */
export function reasoningEffortsForRoute(
  route: string,
  _providerId: string,
  _modelId: string,
  supportedEfforts?: readonly string[] | null,
): string[] {
  if (route !== "subscription" && route !== "frontier") return [];
  return supportedEfforts == null ? [] : [...supportedEfforts];
}

export type ReasoningSelectionState =
  | { kind: "unset" }
  | { kind: "selected"; value: string }
  | { kind: "retained-unavailable"; value: string };

/** Never substitutes a default or nearest option for the user's stored value. */
export function reasoningSelectionState(
  options: readonly string[],
  stored: string | null | undefined,
): ReasoningSelectionState {
  if (stored == null || stored === "") return { kind: "unset" };
  return options.includes(stored)
    ? { kind: "selected", value: stored }
    : { kind: "retained-unavailable", value: stored };
}

/** Kept as a small display adapter for existing callers; the only displayed
 * value is a real stored selection. Defaults are never made to look selected. */
export function displayReasoningEffort(
  _options: readonly string[],
  stored: string | null | undefined,
  _modelId?: string,
  _catalogDefault?: string | null,
): string {
  return stored ?? "";
}

export const LOCAL_REASONING_ON = "on";
export const LOCAL_REASONING_OFF = "off";

/** Sort presentation only. The provider's exact values remain unchanged on the
 * wire, and unrecognized vendor levels retain their relative catalog order. */
const REASONING_DISPLAY_ORDER = ["off", "on", "none", "minimal", "low", "medium", "high", "xhigh", "max"] as const;

export function reasoningPickerOptions(options: readonly string[]): string[] {
  const rank = (value: string) => REASONING_DISPLAY_ORDER.findIndex((entry) => entry === value);
  return options.map((value, index) => ({ value, index })).sort((left, right) => {
    const a = rank(left.value);
    const b = rank(right.value);
    if (a >= 0 && b >= 0) return a - b || left.index - right.index;
    if (a >= 0) return -1;
    if (b >= 0) return 1;
    return left.index - right.index;
  }).map(({ value }) => value);
}

/** Codex and Claude Code orchestration modes are harness features, not model
 * reasoning efforts. Scope filtering to their own subscription connections:
 * an unrelated provider may legitimately use an identically named level. */
export function isHarnessOrchestrationChoice(route: string, providerId: string, value: string): boolean {
  if (route !== "subscription") return false;
  const provider = providerId.toLowerCase();
  const option = value.toLowerCase();
  return (provider === "chatgpt" && option === "ultra") ||
    (provider === "claude-subscription" && option === "ultracode");
}

export function reasoningAutoDescription(route: string): string {
  return route === "local" ? "Model default · no override" : "Provider default · no override";
}

export function reasoningToggleDescription(value: string, route: string): string | null {
  if (value === LOCAL_REASONING_OFF) return "Disable thinking";
  if (value === LOCAL_REASONING_ON) return `Enable thinking · ${route === "local" ? "model" : "provider"} default effort`;
  return null;
}

export function reasoningPickerOptionLabel(value: string, route: string): string {
  const detail = reasoningToggleDescription(value, route);
  return detail ? `${localReasoningLabel(value)} — ${detail}` : localReasoningLabel(value);
}

/** Local reasoning capability reported by the loaded model/template. Empty
 * options are unknown until the backend explicitly reports discovery complete
 * and unsupported. */
export interface LocalReasoningCapability {
  discoveryState?: ReasoningCapabilityState;
  thinkingToggle?: { kwarg: string } | null;
  effort?: {
    kwarg: string;
    /** Runtime-validated exact provider values; preserve their order. */
    values: string[];
    /** Proven default is informational only and is never treated as a choice. */
    defaultValue: string | null;
  } | null;
}

/** The combined local control is assembled only from backend-declared
 * capabilities. Toggle Off/On values remain independent of native effort. */
export function localReasoningChoices(capability: LocalReasoningCapability): string[] {
  const choices: string[] = [];
  if (capability.thinkingToggle) choices.push(LOCAL_REASONING_OFF, LOCAL_REASONING_ON);
  if (capability.effort?.values.length) choices.push(...capability.effort.values);
  return reasoningPickerOptions(choices);
}

export function localReasoningCapabilityState(
  capability: LocalReasoningCapability | null | undefined,
): ReasoningCapabilityState {
  if (!capability) return "unknown";
  if (capability.discoveryState) return capability.discoveryState;
  return localReasoningChoices(capability).length > 0 ? "supported" : "unknown";
}

export function localReasoningLabel(value: string): string {
  if (value === LOCAL_REASONING_ON) return "On";
  if (value === LOCAL_REASONING_OFF) return "Off";
  return (
    REASONING_EFFORT_LABELS[value as ReasoningEffort] ??
    (value.charAt(0).toUpperCase() + value.slice(1))
  );
}

export function reasoningEffortLabel(value: string, _providerId: string): string {
  return localReasoningLabel(value);
}

/** Local selections obey the same preserve-and-review rule as remote routes. */
export function displayLocalReasoningChoice(
  _capability: LocalReasoningCapability,
  stored: string | null | undefined,
): string {
  return stored ?? "";
}

// ────────────────────────────────────────────────────────────────────────────
// IPC capability adapter — reasoning-capability-contract.md §2.
//
// The backend sends ONE ReasoningCapability per (provider, model, route)
// carrying a `discovery` state. This is the single place that state becomes
// frontend UI state; consumers receive a resolved view and never
// re-interpret `discovery` themselves, so `unknown` (Code Dweller does not
// know) and `no_control` (the model has none) cannot collapse into one
// branch at a call site.

export type IpcReasoningDiscovery =
  | "exact"
  | "gateway_vocab"
  | "native_budget"
  | "no_control"
  | "unknown";

export interface IpcReasoningBudget {
  min: number;
  max: number;
  /** Provider-documented dynamic value (e.g. Gemini -1). */
  dynamic?: number;
  /** Provider-documented "off" value (e.g. Gemini 0 disables). */
  disable?: number;
}

export interface IpcReasoningCapability {
  discovery: IpcReasoningDiscovery;
  /** exact | gateway_vocab: exact allowed effort strings, provider order
   *  preserved. Never padded, never re-sorted, never inferred. */
  efforts?: string[];
  /** native_budget only. */
  budget?: IpcReasoningBudget;
  /** Provider default — display metadata only; never auto-applied to the
   *  user's selection. */
  defaultEffort?: string | null;
  canDisable?: boolean;
  offValue?: string | number | boolean | null;
  /** OpenRouter mandatory=true: cannot disable, "none" rejected. */
  mandatory?: boolean;
  source?: string;
  fetchedAt?: number;
  cacheVersion?: number;
  wire?: unknown;
}

/** §1: what a `gateway_vocab` capability offers when the payload carries no
 * explicit list — the OpenRouter gateway vocabulary, in contract order.
 * This is provider metadata for discovery `gateway_vocab` ONLY; it is never a
 * generic fallback scale for a model whose capabilities are unknown. */
export const GATEWAY_VOCAB_EFFORTS: readonly string[] = [
  "max",
  "xhigh",
  "high",
  "medium",
  "low",
  "minimal",
  "none",
];

export type ReasoningControl =
  | { kind: "level"; options: string[] }
  | { kind: "budget"; budget: IpcReasoningBudget | null }
  | { kind: "none" }
  | { kind: "unknown" };

export interface ReasoningCapabilityView {
  state: ReasoningCapabilityState;
  control: ReasoningControl;
  /** Exact option strings in provider order; empty unless kind === "level". */
  options: string[];
}

const IPC_DISCOVERIES: readonly string[] = [
  "exact",
  "gateway_vocab",
  "native_budget",
  "no_control",
  "unknown",
];

function asBudget(raw: unknown): IpcReasoningBudget | null {
  if (!raw || typeof raw !== "object") return null;
  const record = raw as Record<string, unknown>;
  if (typeof record.min !== "number" || typeof record.max !== "number" || !Number.isSafeInteger(record.min) || !Number.isSafeInteger(record.max) || record.min > record.max) return null;
  const budget: IpcReasoningBudget = { min: record.min, max: record.max };
  if (typeof record.dynamic === "number" && Number.isSafeInteger(record.dynamic)) budget.dynamic = record.dynamic;
  if (typeof record.disable === "number" && Number.isSafeInteger(record.disable)) budget.disable = record.disable;
  return budget;
}

/** Read the §2 payload verbatim. Rust serde emits snake_case by default while
 * frontier rows arrive camelCased, so both casings of the SAME §2 fields are
 * accepted — tolerance for one shape, not a reshaping of the contract. An
 * unrecognized `discovery` value yields null: it is honestly unknown, never
 * coerced to unsupported. */
export function normalizeIpcReasoningCapability(raw: unknown): IpcReasoningCapability | null {
  if (!raw || typeof raw !== "object" || Array.isArray(raw)) return null;
  const record = raw as Record<string, unknown>;
  const discovery = record.discovery;
  if (typeof discovery !== "string" || !IPC_DISCOVERIES.includes(discovery)) return null;
  const capability: IpcReasoningCapability = { discovery: discovery as IpcReasoningDiscovery };
  if (Array.isArray(record.efforts) && record.efforts.every((value) => typeof value === "string")) {
    capability.efforts = [...(record.efforts as string[])];
  }
  const budget = asBudget(record.budget);
  if (budget) capability.budget = budget;
  const defaultEffort = record.defaultEffort ?? record.default_effort;
  if (defaultEffort === null || typeof defaultEffort === "string") capability.defaultEffort = defaultEffort;
  const canDisable = record.canDisable ?? record.can_disable;
  if (typeof canDisable === "boolean") capability.canDisable = canDisable;
  const offValue = record.offValue ?? record.off_value;
  if (offValue === null || typeof offValue === "string" || typeof offValue === "number" || typeof offValue === "boolean") capability.offValue = offValue;
  if (typeof record.mandatory === "boolean") capability.mandatory = record.mandatory;
  if (typeof record.source === "string") capability.source = record.source;
  const fetchedAt = record.fetchedAt ?? record.fetched_at;
  if (typeof fetchedAt === "number") capability.fetchedAt = fetchedAt;
  const cacheVersion = record.cacheVersion ?? record.cache_version;
  if (typeof cacheVersion === "number") capability.cacheVersion = cacheVersion;
  if ("wire" in record) capability.wire = record.wire;
  return capability;
}

/** Resolve the §2 capability (or, when the backend has not landed it yet, the
 * legacy `supportedReasoningEfforts` array) into one view:
 * - `no_control`  -> unsupported, control `none`   (NO selector, ever)
 * - `unknown`     -> unknown,     control `unknown` (NO selector; pass through
 *                     the stored selection and offer a refresh)
 * - `exact`       -> supported level options, verbatim and in provider order
 * - `gateway_vocab` -> supported level options: the payload's list, or the §1
 *                     gateway vocabulary when the payload carries none
 * - `native_budget` -> supported numeric budget control — never a level menu */
export function reasoningCapabilityView(
  capability: unknown,
  legacySupportedEfforts?: readonly string[] | null,
): ReasoningCapabilityView {
  const normalized = normalizeIpcReasoningCapability(capability);
  if (!normalized) {
    const legacy = reasoningCapability(legacySupportedEfforts);
    if (legacy.state === "supported") {
      return { state: "supported", control: { kind: "level", options: legacy.options }, options: legacy.options };
    }
    if (legacy.state === "unsupported") {
      return { state: "unsupported", control: { kind: "none" }, options: [] };
    }
    return { state: "unknown", control: { kind: "unknown" }, options: [] };
  }
  switch (normalized.discovery) {
    case "no_control":
      return { state: "unsupported", control: { kind: "none" }, options: [] };
    case "unknown":
      return { state: "unknown", control: { kind: "unknown" }, options: [] };
    case "gateway_vocab": {
      const options = normalized.efforts ? [...normalized.efforts] : [...GATEWAY_VOCAB_EFFORTS];
      if (normalized.mandatory) {
        const index = options.indexOf("none");
        if (index >= 0) options.splice(index, 1);
      }
      return { state: "supported", control: { kind: "level", options }, options };
    }
    case "native_budget":
      if (!normalized.budget) return { state: "unknown", control: { kind: "unknown" }, options: [] };
      return {
        state: "supported",
        control: { kind: "budget", budget: normalized.budget ?? null },
        options: [],
      };
    case "exact": {
      if (!normalized.efforts) return { state: "unknown", control: { kind: "unknown" }, options: [] };
      const efforts = normalized.efforts;
      // §1: only an explicit empty set means "known to have no control".
      if (efforts.length === 0) return { state: "unsupported", control: { kind: "none" }, options: [] };
      const options = [...efforts];
      return { state: "supported", control: { kind: "level", options }, options };
    }
  }
}

const BUDGET_INTEGER = /^-?\d+$/;

/** Selection state against a native numeric budget (§3): an in-range value,
 * or a provider-documented dynamic/disable value, passes through verbatim; a
 * level string carried over from another model, or an out-of-range number,
 * becomes retained-unavailable for explicit review. There is no level→token
 * map here — none is ever invented, and no default is ever substituted. */
export function reasoningBudgetSelectionState(
  budget: IpcReasoningBudget | null | undefined,
  stored: string | null | undefined,
): ReasoningSelectionState {
  if (stored == null || stored === "") return { kind: "unset" };
  // Bounds unpublished: pass the stored value through untouched rather than
  // claim an unavailability we cannot prove.
  if (!budget) return { kind: "selected", value: stored };
  if (!BUDGET_INTEGER.test(stored.trim())) return { kind: "retained-unavailable", value: stored };
  const tokens = Number(stored.trim());
  if (budget.dynamic !== undefined && tokens === budget.dynamic) return { kind: "selected", value: stored };
  if (budget.disable !== undefined && tokens === budget.disable) return { kind: "selected", value: stored };
  if (tokens >= budget.min && tokens <= budget.max) return { kind: "selected", value: stored };
  return { kind: "retained-unavailable", value: stored };
}

/** Selection state for any resolved control. Level controls use exact
 * membership; budget controls the documented numeric range; none/unknown
 * surface a stored value for review instead of dropping it silently. */
export function reasoningSelectionForControl(
  control: ReasoningControl,
  stored: string | null | undefined,
): ReasoningSelectionState {
  if (control.kind === "level") return reasoningSelectionState(control.options, stored);
  if (control.kind === "budget") return reasoningBudgetSelectionState(control.budget, stored);
  return reasoningSelectionState([], stored);
}

/** A change to a model with a KNOWN incompatible reasoning vocabulary must
 * release the old model's override, not guess its nearest effort or transmit
 * an invalid value. The empty string is the explicit session-owned Auto
 * override (distinct from a missing binding that inherits preferences).
 * Unknown capabilities are never a reason to discard an existing choice. */
export function incompatibleReasoningChoice(
  view: ReasoningCapabilityView,
  stored: string | null | undefined,
): string | null {
  if (view.state !== "supported") return null;
  if (view.control.kind === "level" && view.control.options.length === 0) return null;
  const choice = reasoningSelectionForControl(view.control, stored);
  return choice.kind === "retained-unavailable" ? choice.value : null;
}

/** One-line range description for the numeric control — provider numbers
 * only, never a guessed level→token mapping. */
export function describeReasoningBudget(budget: IpcReasoningBudget | null | undefined): string | null {
  if (!budget) return null;
  const parts = [`${budget.min}-${budget.max} tokens`];
  if (budget.dynamic !== undefined) parts.push(`${budget.dynamic} = dynamic`);
  if (budget.disable !== undefined) parts.push(`${budget.disable} = disabled`);
  return parts.join(" · ");
}

/** The ReasoningCapability.cacheVersion schema (§2) this build understands.
 * Bump when the capability payload's meaning changes; a persisted cache
 * written under any other version must not be shown as current. */
// v2 invalidates v1's incorrect sparse-model capability classifications.
export const REASONING_CAPABILITY_SCHEMA_VERSION = 2;

/** A persisted §2 capability is current only when its cacheVersion matches
 * the schema this build understands. Missing/absent = stale, not current. */
export function cachedCapabilityIsFresh(cacheVersion: unknown): boolean {
  return (
    typeof cacheVersion === "number" &&
    Number.isInteger(cacheVersion) &&
    cacheVersion === REASONING_CAPABILITY_SCHEMA_VERSION
  );
}

/** Return the capability only if it may be displayed as current; otherwise
 * null, so the UI shows "capabilities unknown" rather than a stale set. */
export function freshCachedCapability(capability: unknown): IpcReasoningCapability | null {
  const normalized = normalizeIpcReasoningCapability(capability);
  if (!normalized) return null;
  return cachedCapabilityIsFresh(normalized.cacheVersion) ? normalized : null;
}

// ────────────────────────────────────────────────────────────────────────────
// Route resolution + the §3 send rule.

/** The catalog row shape a remote route reads: the §2 capability object plus
 *  the legacy efforts array. Pure data — no store access, no model-name
 *  inference. */
export interface RemoteReasoningModel {
  reasoningCapability?: unknown;
  supportedReasoningEfforts?: readonly string[] | null;
}

/** Resolve one route's capability view through the single §2 adapter. This
 *  mirrors exactly what ReasoningEffortControl renders for the picker, so the
 *  options the user SEES and the rule the send gate ENFORCES read the same
 *  source: local routes use the loaded template's declared capability;
 *  subscription/frontier use the catalog row's §2 object (legacy array as
 *  fallback); any other route is honestly `unknown` — never a generic option
 *  scale. */
export function resolveReasoningCapabilityView(
  route: string,
  catalogModel: RemoteReasoningModel | null | undefined,
  localCapability: LocalReasoningCapability | null | undefined,
  providerId = "",
): ReasoningCapabilityView {
  if (route === "local") {
    if (!localCapability) {
      return { state: "unknown", control: { kind: "unknown" }, options: [] };
    }
    const options = localReasoningChoices(localCapability);
    return {
      state: localReasoningCapabilityState(localCapability),
      control: { kind: "level", options },
      options,
    };
  }
  if (route !== "subscription" && route !== "frontier") {
    return { state: "unknown", control: { kind: "unknown" }, options: [] };
  }
  const view = reasoningCapabilityView(catalogModel?.reasoningCapability, catalogModel?.supportedReasoningEfforts);
  if (view.control.kind !== "level") return view;
  const options = view.options.filter((value) => !isHarnessOrchestrationChoice(route, providerId, value));
  if (options.length === view.options.length) return view;
  if (options.length === 0) return { state: "unsupported", control: { kind: "none" }, options: [] };
  return { ...view, control: { kind: "level", options }, options };
}

/** §3 — the send rule for a stored selection S against a resolved view V.
 *
 * Returns a human-readable blocking reason, or null when the send may go:
 * - V is `supported` and S is retained-unavailable (KNOWN incompatible) ->
 *   BLOCK. The wire must never snap or substitute; the user re-picks or
 *   Clears. The reason names the retained value so the composer can point
 *   at the exact choice that has to change.
 * - V is `unknown` -> never block: Code Dweller does not know enough to
 *   clamp, so S transmits verbatim (pass-through).
 * - V is `unsupported` (no_control) -> never block: no reasoning field is
 *   transmitted at all.
 * - S unset or selected -> nothing to block. */
export function reasoningSendBlockReason(
  view: ReasoningCapabilityView,
  stored: string | null | undefined,
): string | null {
  if (view.state !== "supported") return null;
  const selection = reasoningSelectionForControl(view.control, stored);
  if (selection.kind !== "retained-unavailable") return null;
  return `Saved reasoning choice "${selection.value}" is not offered by this model. Pick a supported option or clear the saved choice.`;
}
