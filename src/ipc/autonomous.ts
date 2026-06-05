import { invoke } from "../diagnostics/transitionInstrumentation";
import { useSessionUiStore } from "../stores/sessionUiStore";

export const AUTONOMOUS_COMMANDS = {
  getState: "autonomous_get_state",
  setState: "autonomous_set_state",
  evaluateAction: "autonomous_evaluate_action",
  readActionLog: "autonomous_read_action_log",
  getSecurityState: "autonomous_get_security_state",
  acknowledgeTamper: "autonomous_acknowledge_tamper",
} as const;

export type AutonomousMode = "manual" | "autonomous" | "fafo";

export interface AutonomousStateSnapshot {
  enabled: boolean;
  paused: boolean;
  fafo: boolean;
}

export interface AutonomousStateUpdate {
  enabled?: boolean;
  paused?: boolean;
  fafo?: boolean;
}

export interface AutonomousEvaluationInput {
  actionType: string;
  description: string;
  target?: string | null;
  mode?: AutonomousMode | null;
  snapshotAvailable?: boolean;
  snapshotId?: string | null;
}

export interface AutonomousEvaluationResult {
  actionClass: string;
  decision: "allow" | "prompt";
  promptRequired: boolean;
  silent: boolean;
  reason: string;
  requestId?: string | null;
}

export interface AutonomousSecurityState {
  tamperActive: boolean;
  source?: string | null;
  detail?: string | null;
  requiresAcknowledgement: boolean;
}

export interface ActionLogEntryView {
  id?: string | null;
  timestamp?: string | null;
  actionType?: string | null;
  description?: string | null;
  target?: string | null;
  mode?: string | null;
  cancelled?: boolean | null;
}



function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

export async function autonomousGetState(): Promise<AutonomousStateSnapshot> {
  try {
    return await invoke<AutonomousStateSnapshot>(AUTONOMOUS_COMMANDS.getState);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return { enabled: true, paused: false, fafo: false };
  }
}

export async function autonomousSetState(update: AutonomousStateUpdate): Promise<AutonomousStateSnapshot> {
  const next = await invoke<AutonomousStateSnapshot>(AUTONOMOUS_COMMANDS.setState, { update });
  if (next.enabled || next.fafo) {
    void useSessionUiStore.getState().triggerHint("autonomous_enabled", "surface:autonomous-state");
  }
  return next;
}

export async function autonomousEvaluateAction(action: AutonomousEvaluationInput): Promise<AutonomousEvaluationResult> {
  return invoke<AutonomousEvaluationResult>(AUTONOMOUS_COMMANDS.evaluateAction, { action });
}

export async function autonomousReadActionLog(): Promise<ActionLogEntryView[]> {
  return invoke<ActionLogEntryView[]>(AUTONOMOUS_COMMANDS.readActionLog);
}

export async function autonomousGetSecurityState(): Promise<AutonomousSecurityState> {
  try {
    return await invoke<AutonomousSecurityState>(AUTONOMOUS_COMMANDS.getSecurityState);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return { tamperActive: false, source: null, detail: null, requiresAcknowledgement: false };
  }
}

export async function autonomousAcknowledgeTamper(): Promise<AutonomousSecurityState> {
  try {
    return await invoke<AutonomousSecurityState>(AUTONOMOUS_COMMANDS.acknowledgeTamper);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return { tamperActive: false, source: null, detail: null, requiresAcknowledgement: false };
  }
}

