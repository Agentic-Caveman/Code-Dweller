import type { ExecutionEvent } from "../ipc/executionStream";

export type ViewportTabId =
  | "live_diff"
  | "status"
  | "code"
  | "terminal"
  | "browser"
  | "reasoning";

// PLAN-GATE-001 lifecycle events. The artifacts themselves live in their own
// panel now, so these land on Status: the viewport still reports that something
// happened, and the panel holds the thing that happened. These are Code Mode
// plan events; the agentic planner that had its own plan* events is gone.
const ARTIFACT_EVENT_TYPES = new Set([
  "planartifactcreated",
  "planaccepted",
  "planrejected",
  "planrevisionrequested",
  "plantasklistcreated",
  "plantaskupdated",
  "plantaskgateblocked",
  "implementationsummarycreated",
  "planinterrupted",
  "planresumed",
  "planresumevalidated",
  "plancompleted",
  "plancancelled",
]);

export type ObservationRecord = Record<string, unknown>;

export function isRecord(value: unknown): value is ObservationRecord {
  return Boolean(value && typeof value === "object" && !Array.isArray(value));
}

export function obsType(observation: ObservationRecord): string {
  return String(observation.type ?? observation.eventType ?? "");
}

// The Terminal tab is strictly the "agent run_command" stream: it renders only
// `commandRan` observations whose origin is "agent" (see AgentViewportPanel's
// `terminalObservations` filter). The badge/activity router MUST match that exact
// predicate — otherwise the tab flags on every tool call (there are ~18 `tool*`
// event types plus user-console `command` events) while the tab, which shows
// nothing but agent shell commands, stays empty. That mismatch is the "badge pops
// up but the tab is always empty" bug.
function isAgentRunCommand(source: { type?: unknown; origin?: unknown }): boolean {
  return String(source.type ?? "") === "commandRan" && String(source.origin ?? "") === "agent";
}

export function eventTab(event: ExecutionEvent): ViewportTabId {
  // Exact match first so a generic tool event can never masquerade as terminal.
  if (isAgentRunCommand(event)) return "terminal";
  const type = String(event.type ?? "").toLowerCase();
  if (ARTIFACT_EVENT_TYPES.has(type)) return "status";
  if (type.includes("browser") || type.includes("debug")) return "browser";
  if (type.includes("reason")) return "reasoning";
  if (type.includes("diff")) return "live_diff";
  if (type.includes("code") || type.includes("file")) return "code";
  return "status";
}

export function observationTab(observation: ObservationRecord): ViewportTabId {
  const type = obsType(observation);
  if (type === "browserAction") return "browser";
  if (type === "commandRan") return isAgentRunCommand({ type, origin: observation.origin }) ? "terminal" : "status";
  if (type === "reasoningStep") return "reasoning";
  if (type === "codeActivity") return "code";
  return "status";
}
