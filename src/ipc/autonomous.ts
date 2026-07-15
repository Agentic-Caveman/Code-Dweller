import { invoke } from "../diagnostics/transitionInstrumentation";
import { useSessionUiStore } from "../stores/sessionUiStore";

export const AUTONOMOUS_COMMANDS = {
  getState: "autonomous_get_state",
  setState: "autonomous_set_state",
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

export interface AutonomousSecurityState {
  tamperActive: boolean;
  source?: string | null;
  detail?: string | null;
  requiresAcknowledgement: boolean;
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

