import { listen, type UnlistenFn } from "@tauri-apps/api/event";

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
