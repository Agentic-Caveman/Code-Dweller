import { invoke } from "../diagnostics/transitionInstrumentation";
import type { RuntimeLaneState } from "./modelControl";

export const RUNTIME_LANE_COMMANDS = {
  getState: "runtime_lane_get_state",
} as const;



function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

async function fetchJson<T>(path: string): Promise<T> {
  const response = await fetch(path, { cache: "no-store" });
  if (!response.ok) throw new Error(`${path} returned HTTP ${response.status}`);
  return response.json() as Promise<T>;
}

export async function runtimeLaneGetState(): Promise<RuntimeLaneState> {
  if (hasTauriRuntime()) return invoke<RuntimeLaneState>(RUNTIME_LANE_COMMANDS.getState);
  return fetchJson<RuntimeLaneState>("/__codedweller/runtime-lane-state");
}
