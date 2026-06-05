import { invoke } from "../diagnostics/transitionInstrumentation";

export const TOOL_COMMANDS = {
  registryList: "tools_registry_list",
  collectCalls: "tools_collect_calls",
  executeCall: "tools_execute_call",
  runProbe: "tools_run_probe",
} as const;

export interface ToolsProbeSummary {
  chunk: "T-16b";
  dataRoot: string;
  registryListsAllTools: boolean;
  registryToolCount: number;
  readFileExecutes: boolean;
  writeFileExecutes: boolean;
  toolLoopResetsPerTask: boolean;
  noProgressLoopTerminates: boolean;
  passCeilingAbsent: boolean;
  soulWriteBlocked: boolean;
  shellAllowlistEnforced: boolean;
  shellAllowlistAllowedCommand: boolean;
  nativeAndEnvelopeNormalizeIdentically: boolean;
  parsedArgsOnly: boolean;
  malformedTransportRejected: boolean;
  correctiveFeedbackTurn: boolean;
  arbitrationNativeOverEnvelope: boolean;
  toolsDisabledTreatsEnvelopeAsText: boolean;
  responsesHasNoEnvelopeFallback: boolean;
  promptInjectionToolOutputBoundary: boolean;
  diagnosticEventForwarded: boolean;
  browserDomConfirmed: boolean;
  timestamp: string;
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

async function fetchDevJson<T>(path: string): Promise<T> {
  const response = await fetch(path, { cache: "no-store" });
  if (!response.ok) throw new Error(`Tooling fallback unavailable: ${path}`);
  return response.json() as Promise<T>;
}

export async function toolsRunProbe(): Promise<ToolsProbeSummary> {
  try {
    return await invoke<ToolsProbeSummary>(TOOL_COMMANDS.runProbe);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevJson<ToolsProbeSummary>("/__codedweller/tooling-verification-state");
  }
}
