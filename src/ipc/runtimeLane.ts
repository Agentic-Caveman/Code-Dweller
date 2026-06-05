import { invoke } from "../diagnostics/transitionInstrumentation";
import type { RuntimeLane, RuntimeLaneState } from "./modelControl";

export const RUNTIME_LANE_COMMANDS = {
  getState: "runtime_lane_get_state",
  runProbe: "runtime_lane_run_probe",
} as const;

export interface RuntimeLaneProbeSummary {
  chunk: "T-28";
  dataRoot: string;
  storePath: string;
  modelLaunchConfigPath: string;
  allLanesResolve: boolean;
  resolvedLanes: RuntimeLane[];
  storePersisted: boolean;
  storeUnderDataRoot: boolean;
  probeSkippedWhenUnchanged: boolean;
  skipLatencyMs: number;
  probeRunsOnChange: boolean;
  fallbackLaneUsed: boolean;
  recommendedParallelWritten: boolean;
  sidecarConsumesParallel: boolean;
  ffmpegDetectionPersisted: boolean;
  ffmpegAbsentFixtureSurfaces: boolean;
  wslRequiresOptIn: boolean;
  migrationNoticePathConfirmed: boolean;
  updateSuggestionOnlyOnChangedFailure: boolean;
  laneBinaryDeclared: boolean;
  firstRunNotDuplicated: boolean;
  browserDomConfirmed: boolean;
  timestamp: string;
}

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

export async function runtimeLaneRunProbe(): Promise<RuntimeLaneProbeSummary> {
  if (hasTauriRuntime()) return invoke<RuntimeLaneProbeSummary>(RUNTIME_LANE_COMMANDS.runProbe);
  return fetchJson<RuntimeLaneProbeSummary>("/__codedweller/runtime-lane-verification-state");
}
