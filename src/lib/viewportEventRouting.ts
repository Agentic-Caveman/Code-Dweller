import type { ExecutionEvent } from "../ipc/executionStream";

export type ViewportTabId = "live_diff" | "status" | "code" | "terminal" | "browser" | "reasoning";

export type ObservationRecord = Record<string, unknown>;

export function isRecord(value: unknown): value is ObservationRecord {
  return Boolean(value && typeof value === "object" && !Array.isArray(value));
}

export function obsType(observation: ObservationRecord): string {
  return String(observation.type ?? observation.eventType ?? "");
}

export function eventTab(event: ExecutionEvent): ViewportTabId {
  const type = String(event.type ?? "").toLowerCase();
  if (type.includes("browser") || type.includes("debug")) return "browser";
  if (type.includes("command") || type.includes("terminal") || type.includes("tool")) return "terminal";
  if (type.includes("reason")) return "reasoning";
  if (type.includes("diff")) return "live_diff";
  if (type.includes("code") || type.includes("file")) return "code";
  return "status";
}

export function observationTab(observation: ObservationRecord): ViewportTabId {
  const type = obsType(observation);
  if (type === "browserAction") return "browser";
  if (type === "commandRan" || type === "toolExecuted" || type === "tool_executed") return "terminal";
  if (type === "reasoningStep") return "reasoning";
  if (type === "codeActivity") return "code";
  return "status";
}
