import { invoke } from "../diagnostics/transitionInstrumentation";
import type { TaskBoardTask } from "./taskBoard";

export const VIEWPORT_COMMANDS = {
  runProbe: "viewport_run_probe",
} as const;

export interface ViewportProbeSummary {
  chunk: "T-26a" | string;
  dataRoot: string;
  viewportOpensDocked: boolean;
  popoutAlwaysOnTop: boolean;
  taskSelectorListsAllStatesWithSecondaryLabels: boolean;
  selectingTaskLoadsObservations: boolean;
  statusLiveAndHistorical: boolean;
  codeStreamAndDiff: boolean;
  terminalAgentOnlyReadOnly: boolean;
  browserLiveAndHistorical: boolean;
  reasoningLiveAndHistorical: boolean;
  tabActivityIndicators: boolean;
  historicalSelectionStopsLiveUpdates: boolean;
  tauriListenSubscriptions: boolean;
  noElectronIpcChannels: boolean;
  activeTaskId: string;
  completedTaskId: string;
  tasks: TaskBoardTask[];
  observationsByTask: Record<string, unknown[]>;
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

export async function viewportRunProbe(): Promise<ViewportProbeSummary> {
  if (hasTauriRuntime()) return invoke<ViewportProbeSummary>(VIEWPORT_COMMANDS.runProbe);
  return fetchJson<ViewportProbeSummary>("/__codedweller/viewport-verification-state");
}

export async function fetchViewportProbeState(): Promise<ViewportProbeSummary | null> {
  try {
    return await fetchJson<ViewportProbeSummary>("/__codedweller/viewport-verification-state");
  } catch {
    return null;
  }
}
