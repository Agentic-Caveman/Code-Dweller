import { invoke } from "../diagnostics/transitionInstrumentation";

export const HINT_COMMANDS = {
  getState: "hints_get_state",
  markFired: "hints_mark_fired",
  dismiss: "hints_dismiss",
  disableAll: "hints_disable_all",
  setGlobalEnabled: "hints_set_global_enabled",
  resetAll: "hints_reset_all",
  emitProbeEvent: "hints_emit_probe_event",
  runProbe: "hints_run_probe",
} as const;

export type HintId =
  | "task_board_opened"
  | "model_loaded"
  | "task_completed"
  | "context_compact"
  | "frontier_connected"
  | "autonomous_enabled"
  | "incognito_enabled"
  | "session_deleted";

export interface HintRecord {
  enabled: boolean;
  fired: boolean;
  firedAt?: string | null;
  dismissedAt?: string | null;
}

export interface HintStateSnapshot {
  globalEnabled: boolean;
  hints: Record<HintId, HintRecord>;
  path: string;
  dataRoot: string;
  atomicWrite: boolean;
  updatedAt: string;
}

export interface HintProbeEventResult {
  hintId: HintId;
  eventType: string;
  emitted: boolean;
}

export interface HintProbeSummary {
  chunk: "T-27";
  dataRoot: string;
  hintsPath: string;
  typedRustCommands: boolean;
  atomicWrite: boolean;
  underConfigDir: boolean;
  allDefaultHintsSeeded: boolean;
  firedPersists: boolean;
  disableAllSingleWrite: boolean;
  individualDismissSeparate: boolean;
  resetRestoresHints: boolean;
  probeEventEmitterAvailable: boolean;
  browserDomConfirmed: boolean;
  timestamp: string;
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

async function fetchJson<T>(url: string, init?: RequestInit): Promise<T> {
  const response = await fetch(url, { cache: "no-store", ...init });
  if (!response.ok) throw new Error(`${url} returned HTTP ${response.status}`);
  return response.json() as Promise<T>;
}

function postHintAction<T>(action: string, payload: Record<string, unknown> = {}): Promise<T> {
  return fetchJson<T>("/__codedweller/hints-state", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ action, ...payload }),
  });
}

export async function hintsGetState(): Promise<HintStateSnapshot> {
  if (hasTauriRuntime()) return invoke<HintStateSnapshot>(HINT_COMMANDS.getState);
  return fetchJson<HintStateSnapshot>("/__codedweller/hints-state");
}

export async function hintsMarkFired(hintId: HintId, source?: string): Promise<HintStateSnapshot> {
  if (hasTauriRuntime()) return invoke<HintStateSnapshot>(HINT_COMMANDS.markFired, { hintId, source: source ?? null });
  return postHintAction<HintStateSnapshot>("markFired", { hintId, source: source ?? null });
}

export async function hintsDismiss(hintId: HintId): Promise<HintStateSnapshot> {
  if (hasTauriRuntime()) return invoke<HintStateSnapshot>(HINT_COMMANDS.dismiss, { hintId });
  return postHintAction<HintStateSnapshot>("dismiss", { hintId });
}

export async function hintsDisableAll(): Promise<HintStateSnapshot> {
  if (hasTauriRuntime()) return invoke<HintStateSnapshot>(HINT_COMMANDS.disableAll);
  return postHintAction<HintStateSnapshot>("disableAll");
}

export async function hintsSetGlobalEnabled(enabled: boolean): Promise<HintStateSnapshot> {
  if (hasTauriRuntime()) return invoke<HintStateSnapshot>(HINT_COMMANDS.setGlobalEnabled, { enabled });
  return postHintAction<HintStateSnapshot>("setGlobalEnabled", { enabled });
}

export async function hintsResetAll(): Promise<HintStateSnapshot> {
  if (hasTauriRuntime()) return invoke<HintStateSnapshot>(HINT_COMMANDS.resetAll);
  return postHintAction<HintStateSnapshot>("resetAll");
}

export async function hintsEmitProbeEvent(hintId: HintId): Promise<HintProbeEventResult> {
  if (hasTauriRuntime()) return invoke<HintProbeEventResult>(HINT_COMMANDS.emitProbeEvent, { hintId });
  const event =
    hintId === "model_loaded"
      ? { type: "modelLoaded", modelId: "hint-probe-model.gguf" }
      : hintId === "task_completed"
        ? { type: "taskCompleted", taskId: "hint-probe-task", status: "pending_user_review" }
        : hintId === "context_compact"
          ? { type: "tokenCount", current: 700, max: 1000, context_size: 700, frontier_cost_usd: 0 }
          : null;
  if (!event) throw new Error(`No probe event for ${hintId}`);
  window.dispatchEvent(new CustomEvent("codedweller:hint-probe-event", { detail: event }));
  return { hintId, eventType: String(event.type), emitted: true };
}

export async function hintsRunProbe(): Promise<HintProbeSummary> {
  if (hasTauriRuntime()) return invoke<HintProbeSummary>(HINT_COMMANDS.runProbe);
  return fetchJson<HintProbeSummary>("/__codedweller/hint-verification-state");
}

export async function fetchHintProbeState(): Promise<HintProbeSummary | null> {
  try {
    return await fetchJson<HintProbeSummary>("/__codedweller/hint-verification-state");
  } catch {
    return null;
  }
}
