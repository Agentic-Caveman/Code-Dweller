import type { ModelSwitchProvenance } from "../ipc/executionStream";
import type { CanonicalModel } from "../models/modelCatalog";
import { modelPresentation } from "../models/modelPresentation";

function displayModelName(modelId: string | null | undefined, models: readonly CanonicalModel[]): string {
  if (!modelId) return "Unbound";
  // Reuse the exact canonical identity used by the Composer and active-model
  // indicator. Never attempt to prettify or decode a GGUF filename here.
  const identity = modelPresentation(models, modelId);
  if (!identity.model || identity.model.kind !== "local") return identity.label;
  const parts = identity.model.detail?.split(" · ").slice(0, 2) ?? [];
  return [identity.label, ...parts.filter((part) =>
    !identity.label.toLowerCase().includes(part.toLowerCase()))].join(" ");
}

/** Labels the cause of a recorded transition instead of treating every Pulse
 * tick reset or reasoning-only change as a model failure and fallback. */
export function modelSwitchPresentation(record: ModelSwitchProvenance, models: readonly CanonicalModel[] = []): {
  heading: string;
  detail: string;
  reason: string;
  reasoningOnly: boolean;
} {
  const fromBinding = record.fromModelBinding;
  const toBinding = record.toModelBinding;
  const sameModel = fromBinding && toBinding
    ? fromBinding.kind === toBinding.kind
      && fromBinding.providerId === toBinding.providerId
      && fromBinding.modelId === toBinding.modelId
    : Boolean(record.fromModelId && record.toModelId && record.fromModelId === record.toModelId);
  const from = record.fromReasoningEffort ?? "default";
  const to = record.toReasoningEffort ?? "default";
  const reasoningOnly = sameModel && from !== to;
  const failure = record.failureCode?.replace(/_/g, " ");
  const fromName = displayModelName(record.fromModelId, models);
  const toName = displayModelName(record.toModelId, models);
  if (reasoningOnly) {
    return {
      heading: "Reasoning setting changed",
      detail: `${toName}: ${from} → ${to}`,
      reason: record.reason === "pulse_tick_reset"
        ? "New Pulse tick restored configured reasoning"
        : record.reason === "terminal_model_failure"
        ? "Pulse route selection updated reasoning"
        : "Automatic reasoning update",
      reasoningOnly: true,
    };
  }
  if (record.reason === "pulse_tick_reset") {
    return {
      heading: "Pulse reset to primary",
      detail: `${fromName} → ${toName}`,
      reason: "New scheduled run starts with the first-ranked model",
      reasoningOnly: false,
    };
  }
  if (record.reason === "terminal_model_failure") {
    return {
      heading: "Pulse model fallback",
      detail: `${fromName} → ${toName}`,
      reason: failure ? `Terminal provider failure: ${failure}` : "Terminal model failure",
      reasoningOnly: false,
    };
  }
  return {
    heading: "Automatic model switch",
    detail: `${fromName} → ${toName}`,
    reason: failure ?? record.reason ?? "Automatic session model change",
    reasoningOnly: false,
  };
}
