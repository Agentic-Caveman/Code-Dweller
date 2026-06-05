import { invoke } from "../diagnostics/transitionInstrumentation";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export const EXECUTION_EVENT_NAME = "execution-event";

export const EXECUTION_COMMANDS = {
  emitRendererEvent: "execution_emit_renderer_event",
  emitTestError: "execution_emit_test_error",
  emitRapidTestErrors: "execution_emit_rapid_test_errors",
  recordRendererProbe: "execution_record_renderer_probe",
  recordErrorProbe: "error_record_probe",
} as const;

export type ExecutionEvent = {
  type: string;
  [key: string]: unknown;
};

export type RendererProbeSummary = {
  allowedEventReceived: boolean;
  errorEventReceived: boolean;
  rejectedType: string;
  rejectedCode: string;
};

export type ErrorBurstResult = {
  chunk: "T-03";
  dataRoot: string;
  codes: string[];
  executionLogMatches: number;
  errorsLogMatches: number;
  errorsLogNonErrorEvents: number;
  events: ExecutionEvent[];
  timestamp: string;
};

export type ErrorToastProbeSummary = {
  chunk: "T-03";
  dataRoot: string;
  codes: string[];
  executionLogMatches: number;
  errorsLogMatches: number;
  errorsLogNonErrorEvents: number;
  stackRendered: boolean;
  manualDismissed: boolean;
  autoDismissed: boolean;
  independentDismiss: boolean;
  eventSystem: "tauri:event";
  timestamp: string;
};

export async function listenExecutionEvents(handler: (event: ExecutionEvent) => void): Promise<UnlistenFn> {
  return listen<ExecutionEvent>(EXECUTION_EVENT_NAME, (event) => handler(event.payload));
}

export async function emitRendererExecutionEvent(event: ExecutionEvent): Promise<ExecutionEvent> {
  return invoke<ExecutionEvent>(EXECUTION_COMMANDS.emitRendererEvent, { event });
}

export async function emitTestErrorEvent(): Promise<ExecutionEvent> {
  return invoke<ExecutionEvent>(EXECUTION_COMMANDS.emitTestError);
}

export async function emitRapidTestErrors(): Promise<ErrorBurstResult> {
  return invoke<ErrorBurstResult>(EXECUTION_COMMANDS.emitRapidTestErrors);
}

export async function recordRendererProbe(summary: RendererProbeSummary): Promise<void> {
  return invoke<void>(EXECUTION_COMMANDS.recordRendererProbe, { summary });
}

export async function recordErrorProbe(summary: ErrorToastProbeSummary): Promise<void> {
  return invoke<void>(EXECUTION_COMMANDS.recordErrorProbe, { summary });
}
