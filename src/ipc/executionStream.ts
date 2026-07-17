import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { invoke } from "../diagnostics/transitionInstrumentation";

export const EXECUTION_EVENT_NAME = "execution-event";

export type ExecutionEvent = {
  type: string;
  seq?: number;
  sequence?: number;
  [key: string]: unknown;
};

export async function listenExecutionEvents(handler: (event: ExecutionEvent) => void): Promise<UnlistenFn> {
  return listen<ExecutionEvent>(EXECUTION_EVENT_NAME, (event) => handler(event.payload));
}

/** Recover the full durable evidence for a tool call whose heavy payloads were
 *  pruned from frontend timeline state. Backed by the daily execution logs;
 *  resolves to null when the evidence has aged out. */
export async function executionToolCallDetail(toolCallId: string): Promise<ExecutionEvent | null> {
  return invoke<ExecutionEvent | null>("execution_tool_call_detail", { toolCallId });
}
