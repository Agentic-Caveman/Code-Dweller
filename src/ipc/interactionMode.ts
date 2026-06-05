import { invoke } from "../diagnostics/transitionInstrumentation";
import type { InteractionMode } from "../stores/chatHistoryStore";

export const INTERACTION_MODE_COMMANDS = {
  recordProbe: "interaction_mode_record_probe",
} as const;

export interface InteractionModeProbeSummary {
  chunk: "T-23c";
  dataRoot?: string | null;
  modePickerRenders: boolean;
  modeSwitchRecorded: boolean;
  interactionModePersists: boolean;
  cavemanDirectNoTask: boolean;
  agenticCreatesTaskAndOpensBoard: boolean;
  codeKeepsCavemanSoul: boolean;
  codePlaceholderUntilT26c: boolean;
  noCoreModelOrPermissionSwitch: boolean;
  restoredMode: InteractionMode;
  agenticTaskId: string | null;
  browserDomConfirmed: boolean;
  timestamp?: string | null;
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

async function fetchJson<T>(path: string): Promise<T> {
  const response = await fetch(path, { cache: "no-store" });
  if (!response.ok) throw new Error(`${path} returned HTTP ${response.status}`);
  return response.json() as Promise<T>;
}

export async function recordInteractionModeProbe(
  summary: InteractionModeProbeSummary,
): Promise<InteractionModeProbeSummary> {
  return invoke<InteractionModeProbeSummary>(INTERACTION_MODE_COMMANDS.recordProbe, { summary });
}

export async function fetchInteractionModeProbeState(): Promise<InteractionModeProbeSummary | null> {
  try {
    return await fetchJson<InteractionModeProbeSummary>("/__codedweller/interaction-mode-verification-state");
  } catch {
    return null;
  }
}

export async function interactionModeProbeCacheOrNull(): Promise<InteractionModeProbeSummary | null> {
  if (hasTauriRuntime()) return null;
  return fetchInteractionModeProbeState();
}
