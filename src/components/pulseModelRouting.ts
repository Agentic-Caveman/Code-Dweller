import type { CanonicalModel } from "../models/modelCatalog";
import type { Pulse, PulseModelRoutingEntry } from "../ipc/pulse";

export type PulseRoutingLane = "main" | "subagent";

export function splitPulseModelRouting(current: readonly PulseModelRoutingEntry[]): {
  main: PulseModelRoutingEntry[];
  subagent: PulseModelRoutingEntry[];
} {
  return {
    main: current.filter((entry) => entry.role === "both" || entry.role === "caveman"),
    subagent: current.filter((entry) => entry.role === "subagent"),
  };
}

/** The backend continues accepting one flat array, with independently ranked
 * Main entries first and Sub-agent entries second. The active Main/Both model
 * takes precedence for subagents at execution time; do not fold or delete the
 * reserved Sub-agent ranks here because they are needed on Main fallback. */
export function serializePulseModelRouting(
  main: readonly PulseModelRoutingEntry[],
  subagent: readonly PulseModelRoutingEntry[],
): PulseModelRoutingEntry[] {
  return [
    ...main.map((entry) => ({ ...entry, role: entry.role === "both" ? "both" as const : "caveman" as const })),
    ...subagent.map((entry) => ({ ...entry, role: "subagent" as const })),
  ];
}

export function replacePulseModelLane(
  current: readonly PulseModelRoutingEntry[],
  lane: PulseRoutingLane,
  replacement: readonly PulseModelRoutingEntry[],
): PulseModelRoutingEntry[] {
  const lanes = splitPulseModelRouting(current);
  return serializePulseModelRouting(
    lane === "main" ? replacement : lanes.main,
    lane === "subagent" ? replacement : lanes.subagent,
  );
}

/** Preserve legacy single-model Pulses until the backend has migrated them. */
export function pulseModelRoutingFrom(pulse: Pick<Pulse, "modelRouting" | "modelBinding"> | null | undefined): PulseModelRoutingEntry[] {
  if (!pulse) return [];
  if (pulse.modelRouting?.length) {
    const routes = pulse.modelRouting.map((entry) => ({ ...entry, modelBinding: { ...entry.modelBinding } }));
    const lanes = splitPulseModelRouting(routes);
    return serializePulseModelRouting(lanes.main, lanes.subagent);
  }
  return pulse.modelBinding ? [{ modelBinding: { ...pulse.modelBinding }, role: "both" }] : [];
}

export function routingModelKey(entry: PulseModelRoutingEntry): string {
  const binding = entry.modelBinding;
  return `${binding.kind === "api_key" ? "frontier" : binding.kind}:${binding.providerId}:${binding.modelId}`;
}

export function routingEntryForModel(model: CanonicalModel, role: PulseModelRoutingEntry["role"]): PulseModelRoutingEntry {
  return {
    modelBinding: {
      kind: model.kind,
      providerId: model.providerId,
      modelId: model.modelId,
      contextMax: model.contextMax ?? 1,
    },
    role,
    reasoningEffort: null,
  };
}

/** Deduplicate only within the selected role's list. A Sub-agent reserve may
 * deliberately name the same model as Main; when Main is Both it temporarily
 * overrides the reserve without deleting the independent fallback rank. */
export function addOrUpdatePulseModel(
  current: readonly PulseModelRoutingEntry[],
  model: CanonicalModel,
  role: PulseModelRoutingEntry["role"],
): PulseModelRoutingEntry[] {
  const lane: PulseRoutingLane = role === "subagent" ? "subagent" : "main";
  const groups = splitPulseModelRouting(current);
  const next = [...groups[lane]];
  const replacement = routingEntryForModel(model, role);
  const found = next.findIndex((entry) => routingModelKey(entry) === model.key);
  if (found === -1) return replacePulseModelLane(current, lane, [...next, replacement]);
  next[found] = { ...next[found], role };
  return replacePulseModelLane(current, lane, next);
}

export function reorderPulseModel(
  current: readonly PulseModelRoutingEntry[],
  from: number,
  delta: -1 | 1,
): PulseModelRoutingEntry[] {
  const to = from + delta;
  if (from < 0 || from >= current.length || to < 0 || to >= current.length) return [...current];
  const next = [...current];
  [next[from], next[to]] = [next[to], next[from]];
  return next;
}
