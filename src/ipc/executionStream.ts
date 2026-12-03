import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { invoke } from "../diagnostics/transitionInstrumentation";
import { recordUiEventActivity, recordUiExecutionSubscribers } from "../diagnostics/uiLagFlightRecorder";
import { useSessionRuntimeStore } from "../stores/sessionRuntimeStore";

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

// Multiple stores used to register independent native Tauri listeners for the
// same high-volume stream. A single bridge fans out the *same* normalized event
// to interested consumers, without multiplying WebView IPC callbacks.
const executionSubscribers = new Set<{ handler: (event: ExecutionEvent) => void }>();
const reportedSubscriberFailures = new WeakSet<{ handler: (event: ExecutionEvent) => void }>();
let executionBridge: Promise<UnlistenFn> | null = null;
let receivedExecutionEvents = 0;

export function executionEventBridgeStats(): { received: number; subscribers: number } {
  return { received: receivedExecutionEvents, subscribers: executionSubscribers.size };
}

export async function listenExecutionEvents(handler: (event: ExecutionEvent) => void): Promise<UnlistenFn> {
  const subscriber = { handler };
  executionSubscribers.add(subscriber);
  recordUiExecutionSubscribers(executionSubscribers.size);
  if (!executionBridge) {
    executionBridge = listen<ExecutionEvent>(EXECUTION_EVENT_NAME, (event) => {
      receivedExecutionEvents += 1;
      recordUiEventActivity("executionEvent");
      const normalized = normalizeExecutionEvent(event.payload);
      if ((normalized.type === "subscriptionStreamRecovery"
        || normalized.type === "providerPassRecovery")
        && typeof normalized.requestId === "string"
        && (normalized.result === "retrying" || normalized.result === "waiting" || normalized.result === "resuming"
          || normalized.result === "recovered" || normalized.result === "exhausted" || normalized.result === "cancelled")) {
        useSessionRuntimeStore.getState().recordProviderRecovery(
          normalized.requestId,
          normalized.result === "waiting" || normalized.result === "retrying",
          {
            result: normalized.result,
            attempt: typeof normalized.attempt === "number" ? normalized.attempt : undefined,
            limit: typeof normalized.recoveryLimit === "number" ? normalized.recoveryLimit : undefined,
          },
        );
      }
      // One faulty panel must not prevent permissions, execution history, or
      // other subscribers from observing the event. Report only the first
      // exception from that registration to avoid another console flood.
      for (const subscriber of [...executionSubscribers]) {
        try {
          subscriber.handler(normalized);
        } catch (error) {
          if (!reportedSubscriberFailures.has(subscriber)) {
            reportedSubscriberFailures.add(subscriber);
            console.error("[execution-event] subscriber failed", error);
          }
        }
      }
    });
  }
  const bridge = executionBridge;
  try {
    const unlisten = await bridge;
    let disposed = false;
    return () => {
      if (disposed) return;
      disposed = true;
      executionSubscribers.delete(subscriber);
      recordUiExecutionSubscribers(executionSubscribers.size);
      if (executionSubscribers.size === 0 && executionBridge === bridge) {
        executionBridge = null;
        unlisten();
      }
    };
  } catch (error) {
    executionSubscribers.delete(subscriber);
    recordUiExecutionSubscribers(executionSubscribers.size);
    if (executionBridge === bridge) executionBridge = null;
    throw error;
  }
}

if (import.meta.hot) {
  import.meta.hot.dispose(() => {
    const bridge = executionBridge;
    executionBridge = null;
    executionSubscribers.clear();
    recordUiExecutionSubscribers(0);
    if (bridge) void bridge.then((stop) => stop()).catch(() => undefined);
  });
}

/** Recover the full durable evidence for a tool call whose heavy payloads were
 *  pruned from frontend timeline state. Backed by the daily execution logs;
 *  resolves to null when the evidence has aged out. */
export async function executionToolCallDetail(toolCallId: string): Promise<ExecutionEvent | null> {
  return invoke<ExecutionEvent | null>("execution_tool_call_detail", { toolCallId });
}

/** Backend-validated, durable provenance for a model change whose explicit
 * confirmation is waived by this session's Autonomous/FAFO mode. */
export async function executionRecordAutonomousModelSwitch(input: {
  sessionId: string;
  toModelId: string;
  toReasoningEffort?: string | null;
  requestId: string;
}): Promise<boolean> {
  return invoke<boolean>("execution_record_autonomous_model_switch", input);
}

export interface ModelSwitchProvenance {
  type: "modelSwitched";
  sessionId: string;
  requestId?: string;
  executionId?: string;
  pulseId?: string;
  role?: "caveman" | "subagent";
  fromModelId?: string | null;
  toModelId?: string | null;
  fromModelBinding?: { kind: string; providerId: string; modelId: string; contextMax?: number } | null;
  toModelBinding?: { kind: string; providerId: string; modelId: string; contextMax?: number } | null;
  fromReasoningEffort?: string | null;
  toReasoningEffort?: string | null;
  reason?: string;
  failureCode?: string | null;
  initiator?: string;
  timestamp?: string;
}

export function executionModelSwitchHistory(sessionId: string): Promise<ModelSwitchProvenance[]> {
  return invoke<ModelSwitchProvenance[]>("execution_model_switch_history", { sessionId });
}

export type ToolOutputPage = {
  found: boolean;
  reason?: "incomplete" | "not_found" | "no_exact_evidence";
  content?: string;
  offset?: number;
  totalChars?: number;
  nextOffset?: number | null;
};

/** Paged access to exact post-policy output in the owning session. The chat
 * timeline's 10K in-memory display projection is not an output limit. */
export function executionToolCallOutputPage(
  sessionId: string,
  toolCallId: string,
  offset = 0,
): Promise<ToolOutputPage> {
  return invoke<ToolOutputPage>("execution_tool_call_output_page", { sessionId, toolCallId, offset });
}
