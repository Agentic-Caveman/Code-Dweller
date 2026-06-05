import { invoke } from "../diagnostics/transitionInstrumentation";

export const PERMISSION_COMMANDS = {
  getState: "permission_get_state",
  request: "permission_request",
  respond: "permission_respond",
  revokeStanding: "permission_revoke_standing",
  runProbe: "permission_run_probe",
  getPreApproval: "autonomous_get_pre_approval",
  setPreApproval: "autonomous_set_pre_approval",
} as const;

export type PermissionDecision = "allow" | "session" | "standing" | "deny";
export type BrokerMode = "healthy" | "degraded" | "uninitialized";

export interface PermissionRequestInput {
  actionType: string;
  description: string;
}

export interface PermissionRequestOutcome {
  requestId: string;
  actionType: string;
  decision?: string | null;
  prompted: boolean;
  standing: boolean;
}

export interface PermissionRespondInput {
  requestId: string;
  decision: PermissionDecision;
  context?: string | null;
}

export interface PermissionRespondResult {
  success: boolean;
  degraded: boolean;
  reason?: string | null;
  decision?: string | null;
}

export interface PermissionSecurityState {
  mode: BrokerMode;
  degraded: boolean;
  degradedReason?: string | null;
  tamperActive: boolean;
}

export interface PermissionStandingEntry {
  scope: "persistent" | string;
  grantedAt: string;
}

export interface PendingPermissionView {
  requestId: string;
  actionType: string;
  description: string;
  suggestionShown: boolean;
}

export interface PermissionStateSnapshot {
  security: PermissionSecurityState;
  standing: Record<string, PermissionStandingEntry>;
  sessionStanding: string[];
  pending: PendingPermissionView[];
}

export interface PreApprovalState {
  preApprovable: string[];
  hardBoundary: string[];
  preApproved: string[];
}

export interface PermissionProbeSummary {
  chunk: "T-15";
  dataRoot: string;
  brokerInitializesBeforeWindow: boolean;
  oncePermissionNotPersisted: boolean;
  sessionPermissionPersistsDuringSession: boolean;
  sessionPermissionGoneOnRestart: boolean;
  standingPermissionSurvivesRestart: boolean;
  standingPermissionHmacVerified: boolean;
  degradedModeAllowsOnceAndSession: boolean;
  degradedModeDisablesStanding: boolean;
  hmacKeyAbsentFromLogs: boolean;
  hmacKeyAbsentFromRenderer: boolean;
  runCommandSinglePermissionGate: boolean;
  runCommandGateCount: number;
  promptUiRendered: boolean;
  preapprovalPanelUsesCommands: boolean;
  securityState: PermissionSecurityState;
  timestamp: string;
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

async function fetchDevJson<T>(path: string): Promise<T> {
  const response = await fetch(path, { cache: "no-store" });
  if (!response.ok) throw new Error(`Permission fallback unavailable: ${path}`);
  return response.json() as Promise<T>;
}

export async function permissionGetState(): Promise<PermissionStateSnapshot> {
  try {
    return await invoke<PermissionStateSnapshot>(PERMISSION_COMMANDS.getState);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return {
      security: { mode: "healthy", degraded: false, degradedReason: null, tamperActive: false },
      standing: {},
      sessionStanding: [],
      pending: [],
    };
  }
}

export async function permissionRequest(request: PermissionRequestInput): Promise<PermissionRequestOutcome> {
  return invoke<PermissionRequestOutcome>(PERMISSION_COMMANDS.request, { request });
}

export async function permissionRespond(response: PermissionRespondInput): Promise<PermissionRespondResult> {
  try {
    return await invoke<PermissionRespondResult>(PERMISSION_COMMANDS.respond, { response });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return { success: true, degraded: false, reason: null, decision: response.decision };
  }
}

export async function permissionRevokeStanding(actionType: string): Promise<PermissionRespondResult> {
  try {
    return await invoke<PermissionRespondResult>(PERMISSION_COMMANDS.revokeStanding, { actionType });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return { success: true, degraded: false, reason: null, decision: "revoke" };
  }
}

export async function permissionRunProbe(): Promise<PermissionProbeSummary> {
  try {
    return await invoke<PermissionProbeSummary>(PERMISSION_COMMANDS.runProbe);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevJson<PermissionProbeSummary>("/__codedweller/permission-verification-state");
  }
}

export async function autonomousGetPreApproval(): Promise<PreApprovalState> {
  try {
    return await invoke<PreApprovalState>(PERMISSION_COMMANDS.getPreApproval);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return {
      preApprovable: [
        "action:reversible-local",
        "action:destructive-local",
        "action:network-access",
        "action:read-file",
        "action:write-file",
      ],
      hardBoundary: [
        "action:host-destructive",
        "action:secret-egress",
        "action:security-root-mutation",
        "action:host-persistence",
        "action:external-irreversible",
        "action:runtime-bypass",
      ],
      preApproved: ["action:network-access"],
    };
  }
}

export async function autonomousSetPreApproval(preApproved: string[]): Promise<PreApprovalState> {
  try {
    return await invoke<PreApprovalState>(PERMISSION_COMMANDS.setPreApproval, { preApproved });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    const current = await autonomousGetPreApproval();
    const allowed = new Set(current.preApprovable);
    return { ...current, preApproved: preApproved.filter((item) => allowed.has(item)) };
  }
}
