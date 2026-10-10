import { invoke } from "../diagnostics/transitionInstrumentation";
import { useSessionUiStore } from "../stores/sessionUiStore";

export const AUTONOMOUS_COMMANDS = {
  getState: "autonomous_get_state",
  setState: "autonomous_set_state",
  getSecurityState: "autonomous_get_security_state",
  acknowledgeTamper: "autonomous_acknowledge_tamper",
  getActionLogRecoveryOptions: "autonomous_get_action_log_recovery_options",
  resolveActionLogIncident: "autonomous_resolve_action_log_incident",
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

export interface ActionLogRecoveryOptions {
  incidentId: string;
  recoveryRequired: boolean;
}

export function autonomousGetActionLogRecoveryOptions(): Promise<ActionLogRecoveryOptions> {
  return invoke<ActionLogRecoveryOptions>(AUTONOMOUS_COMMANDS.getActionLogRecoveryOptions);
}

export function autonomousResolveActionLogIncident(
  expectedIncidentId: string,
  allowUnverified: boolean,
): Promise<AutonomousSecurityState> {
  return invoke<AutonomousSecurityState>(AUTONOMOUS_COMMANDS.resolveActionLogIncident, {
    expectedIncidentId,
    allowUnverified,
  });
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

export async function autonomousGetState(
  sessionId?: string | null,
): Promise<AutonomousStateSnapshot> {
  try {
    return await invoke<AutonomousStateSnapshot>(AUTONOMOUS_COMMANDS.getState, {
      sessionId: sessionId ?? undefined,
    });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return { enabled: true, paused: false, fafo: false };
  }
}

export async function autonomousSetState(
  update: AutonomousStateUpdate,
  // The session whose mode this is (§5.1). Omitted sets the default a new
  // session is seeded with, not every open session's mode.
  sessionId?: string | null,
): Promise<AutonomousStateSnapshot> {
  const next = await invoke<AutonomousStateSnapshot>(AUTONOMOUS_COMMANDS.setState, {
    update,
    sessionId: sessionId ?? undefined,
  });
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

