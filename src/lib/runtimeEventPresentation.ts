import type { RuntimeActivityItem } from "../ipc/logs";

/**
 * Event names identify durable records, not things the user needs to decipher.
 * This is a typed projection of *known* lifecycle events. No event is treated
 * as a successful task merely because the logging operation ran.
 */
export interface RuntimeEventReading {
  title: string;
  description: string;
  /** An event worth using as the headline for an entire request. */
  salient: boolean;
  /** No empty "What happened" expansion for bookkeeping-only records. */
  hasReadableDetail: boolean;
}

const EVENTS: Record<string, RuntimeEventReading> = {
  modelRequestPrepared: {
    title: "Prepared a model request",
    description: "Code Dweller prepared the request. This step does not say whether the model answered.",
    salient: false, hasReadableDetail: false,
  },
  modelLoaded: {
    title: "Model loaded",
    description: "Code Dweller recorded that the model finished loading.",
    salient: true, hasReadableDetail: false,
  },
  modelUnloaded: {
    title: "Model unloaded",
    description: "Code Dweller recorded the model being unloaded.",
    salient: true, hasReadableDetail: false,
  },
  modelUnloadFailed: {
    title: "Could not unload the model",
    description: "The runtime reported a model unload failure. Technical details contain the recorded cause when available.",
    salient: true, hasReadableDetail: true,
  },
  modelSwitched: {
    title: "Model switched",
    description: "Code Dweller recorded a change to the selected model.",
    salient: true, hasReadableDetail: false,
  },
  reasoningStep: {
    title: "Model reasoning step recorded",
    description: "The runtime recorded a reasoning step; this is not a final answer.",
    salient: false, hasReadableDetail: false,
  },
  subscriptionTransportRetry: {
    title: "Retried the model connection",
    description: "The runtime attempted to recover the model connection after a transport problem.",
    salient: true, hasReadableDetail: true,
  },
  subscriptionStreamRecovery: {
    title: "Recovered the model stream",
    description: "The runtime recorded a successful stream recovery.",
    salient: true, hasReadableDetail: true,
  },
  providerPassRecovery: {
    title: "Attempted provider recovery",
    description: "The runtime attempted to continue after a provider failure. This event alone does not prove the request succeeded.",
    salient: true, hasReadableDetail: true,
  },
  frontierUsageRecorded: {
    title: "Recorded provider usage",
    description: "The runtime recorded usage information for a model request.",
    salient: false, hasReadableDetail: false,
  },
  compactFired: {
    title: "Conversation compacted",
    description: "The runtime recorded context compaction for the conversation.",
    salient: true, hasReadableDetail: true,
  },
  contextPreflightBlocked: {
    title: "Request blocked by context limits",
    description: "The context preflight prevented the request from proceeding.",
    salient: true, hasReadableDetail: true,
  },
  errorOccurred: {
    title: "An error was recorded",
    description: "No specific cause was recorded.",
    salient: true, hasReadableDetail: true,
  },
  assistantFinalized: {
    title: "Assistant response finalized",
    description: "Code Dweller recorded the assistant's response as finalized. This record alone does not confirm delivery.",
    salient: true, hasReadableDetail: false,
  },
  requestFinalized: {
    title: "Request finalized",
    description: "Code Dweller recorded that processing of this request ended. Its result is shown separately when recorded.",
    salient: true, hasReadableDetail: false,
  },
};

export function presentRuntimeEvent(activity: RuntimeActivityItem): RuntimeEventReading | null {
  if (activity.kind === "toolExecution" || activity.kind === "permissionDecision") return null;
  if (activity.kind === "finalAnswer") return EVENTS.assistantFinalized;
  if (activity.kind === "requestFinalization") {
    const result = activity.taskOutcome?.trim().toLowerCase();
    if (["failed", "failure", "error", "blocked"].includes(result ?? "")) {
      return {
        title: "Request finished unsuccessfully",
        description: "The request ended without completing successfully. This finalization record does not identify the cause.",
        salient: true, hasReadableDetail: false,
      };
    }
    if (["completed", "complete", "success", "succeeded", "answered"].includes(result ?? "")) {
      return {
        title: "Request completed",
        description: "The runtime recorded this request as completed.",
        salient: true, hasReadableDetail: false,
      };
    }
    return EVENTS.requestFinalized;
  }
  const action = activity.action?.trim();
  if (action && EVENTS[action]) return EVENTS[action];
  if (activity.kind === "error") return EVENTS.errorOccurred;
  if (activity.kind === "modelRun") return {
    title: "Model activity recorded",
    description: "A model-related event was recorded. Its event type and fields are available in Technical records.",
    salient: false, hasReadableDetail: false,
  };
  return {
    title: "Runtime event recorded",
    description: "An application event was recorded. Its event type and fields are available in Technical records.",
    salient: false, hasReadableDetail: false,
  };
}
