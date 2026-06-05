import { invoke } from "../diagnostics/transitionInstrumentation";
import { useSessionUiStore } from "../stores/sessionUiStore";

export const AUTONOMOUS_COMMANDS = {
  getState: "autonomous_get_state",
  setState: "autonomous_set_state",
  evaluateAction: "autonomous_evaluate_action",
  readActionLog: "autonomous_read_action_log",
  getSecurityState: "autonomous_get_security_state",
  acknowledgeTamper: "autonomous_acknowledge_tamper",
  runProbe: "autonomous_run_probe",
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

export interface AutonomousProbeSummary {
  chunk: "T-16";
  dataRoot: string;
  hardBoundaryPromptsFafo: boolean;
  hardBoundaryPromptsAutonomous: boolean;
  offListAutonomousPrompts: boolean;
  fafoNonHardRunsSilently: boolean;
  destructivePreapprovalRequiresSnapshot: boolean;
  destructivePreapprovalAllowsWithSnapshot: boolean;
  actionLogChainValidatesOnRead: boolean;
  tamperedChainDetected: boolean;
  tamperBannerRendered: boolean;
  chainHeadStoredInKeyring: boolean;
  chainHeadFileAbsent: boolean;
  countdownAbsent: boolean;
  securityState: AutonomousSecurityState;
  timestamp: string;
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

function verificationFilterIncludes(chunk: string) {
  const filter = String(import.meta.env.VITE_CODE_DWELLER_VERIFICATION_FILTER ?? "")
    .split(",")
    .map((item) => item.trim())
    .filter(Boolean);
  return filter.length === 0 || filter.includes(chunk);
}

async function fetchDevJson<T>(path: string): Promise<T> {
  const response = await fetch(path, { cache: "no-store" });
  if (!response.ok) throw new Error(`Autonomous fallback unavailable: ${path}`);
  return response.json() as Promise<T>;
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
    if (!verificationFilterIncludes("T-16")) {
      return { tamperActive: false, source: null, detail: null, requiresAcknowledgement: false };
    }
    const cached = await fetchDevJson<AutonomousProbeSummary>("/__codedweller/autonomous-verification-state").catch(() => null);
    return cached?.securityState ?? { tamperActive: false, source: null, detail: null, requiresAcknowledgement: false };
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

export async function autonomousRunProbe(): Promise<AutonomousProbeSummary> {
  try {
    return await invoke<AutonomousProbeSummary>(AUTONOMOUS_COMMANDS.runProbe);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevJson<AutonomousProbeSummary>("/__codedweller/autonomous-verification-state");
  }
}
