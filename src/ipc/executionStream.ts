import { invoke } from "@tauri-apps/api/core";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";

export const EXECUTION_EVENT_NAME = "execution-event";

export const EXECUTION_COMMANDS = {
  emitRendererEvent: "execution_emit_renderer_event",
  emitTestError: "execution_emit_test_error",
  recordRendererProbe: "execution_record_renderer_probe",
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

export async function listenExecutionEvents(handler: (event: ExecutionEvent) => void): Promise<UnlistenFn> {
  return listen<ExecutionEvent>(EXECUTION_EVENT_NAME, (event) => handler(event.payload));
}

export async function emitRendererExecutionEvent(event: ExecutionEvent): Promise<ExecutionEvent> {
  return invoke<ExecutionEvent>(EXECUTION_COMMANDS.emitRendererEvent, { event });
}

export async function emitTestErrorEvent(): Promise<ExecutionEvent> {
  return invoke<ExecutionEvent>(EXECUTION_COMMANDS.emitTestError);
}

export async function recordRendererProbe(summary: RendererProbeSummary): Promise<void> {
  return invoke<void>(EXECUTION_COMMANDS.recordRendererProbe, { summary });
}

