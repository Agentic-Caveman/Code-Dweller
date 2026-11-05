import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { invoke } from "../diagnostics/transitionInstrumentation";
import { recordUiEventActivity } from "../diagnostics/uiLagFlightRecorder";

export const EXECUTION_EVENT_NAME = "execution-event";

export type ExecutionEvent = {
  type: string;
  seq?: number;
  sequence?: number;
  [key: string]: unknown;
};

/**
 * Add the lifecycle status that newer backends stamp on plan events before
 * they reach the store. This bridge fallback is intentionally limited to
 * legacy events; the reducer must never infer a plan state from incidental
 * fields such as `requiresAcceptance`.
 */
export function normalizeExecutionEvent(event: ExecutionEvent): ExecutionEvent {
  if (typeof event.lifecycleStatus === "string") return event;

  let lifecycleStatus: string | undefined;
  switch (event.type) {
    case "planArtifactCreated":
      lifecycleStatus = event.requiresAcceptance === true ? "awaiting_acceptance" : "auto_accepted";
      break;
    case "planAccepted":
      lifecycleStatus = event.auto === true ? "auto_accepted" : "accepted";
      break;
    case "planRejected":
      lifecycleStatus = "rejected";
      break;
    case "planRevisionRequested":
      lifecycleStatus = "awaiting_acceptance";
      break;
    case "planTaskListCreated":
    case "planTaskUpdated":
    case "planTaskGateBlocked":
      lifecycleStatus = "implementing";
      break;
    case "implementationSummaryCreated":
    case "planCompleted":
      lifecycleStatus = "complete";
      break;
    case "planInterrupted":
      lifecycleStatus = "interrupted";
      break;
    case "planResumed":
      lifecycleStatus = event.validation === "workspace_drift" ? "verifying_resume" : "implementing";
      break;
    case "planResumeValidated":
      lifecycleStatus = "implementing";
      break;
    case "planCancelled":
      lifecycleStatus = "cancelled";
      break;
    default:
      return event;
  }
  return { ...event, lifecycleStatus };
}

export async function listenExecutionEvents(handler: (event: ExecutionEvent) => void): Promise<UnlistenFn> {
  return listen<ExecutionEvent>(EXECUTION_EVENT_NAME, (event) => {
    recordUiEventActivity("executionEvent");
    handler(normalizeExecutionEvent(event.payload));
  });
}

/** Recover the full durable evidence for a tool call whose heavy payloads were
 *  pruned from frontend timeline state. Backed by the daily execution logs;
 *  resolves to null when the evidence has aged out. */
export async function executionToolCallDetail(toolCallId: string): Promise<ExecutionEvent | null> {
  return invoke<ExecutionEvent | null>("execution_tool_call_detail", { toolCallId });
}
