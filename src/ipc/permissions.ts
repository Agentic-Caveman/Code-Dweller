import { invoke } from "../diagnostics/transitionInstrumentation";

export const PERMISSION_COMMANDS = {
  getState: "permission_get_state",
  respond: "permission_respond",
  revokeStanding: "permission_revoke_standing",
  revokeSessionStanding: "permission_revoke_session_standing",
  acknowledgeTamper: "permission_acknowledge_tamper",
  getPreApproval: "autonomous_get_pre_approval",
  setPreApproval: "autonomous_set_pre_approval",
  protectedPolicyGetState: "protected_policy_get_state",
  protectedPolicySetBuiltin: "protected_policy_set_builtin",
  protectedPolicySetCustomEntries: "protected_policy_set_custom_entries",
} as const;

export type PermissionDecision = "allow" | "session" | "standing" | "deny";
export type BrokerMode = "healthy" | "degraded" | "uninitialized";

export interface PermissionRequestInput {
  actionType: string;
  description: string;
}

export interface PermissionRespondInput {
  requestId: string;
  decision: PermissionDecision;
  context?: string | null;
  sessionId?: string | null;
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
  reasonCode?: string | null;
  acknowledged?: boolean;
}

export interface PermissionStandingDisplay {
  label: string;
  command: string | null;
  cwd: string | null;
}

export interface PermissionStandingEntry {
  scope: "persistent" | string;
  grantedAt: string;
  display: PermissionStandingDisplay;
}

export interface PermissionSessionStandingEntry {
  grantKey: string;
  display: PermissionStandingDisplay;
}

export interface PendingPermissionView {
  requestId: string;
  sessionId?: string | null;
  actionType: string;
  description: string;
  suggestionShown: boolean;
}

export interface PermissionStateSnapshot {
  security: PermissionSecurityState;
  standing: Record<string, PermissionStandingEntry>;
  sessionStanding: PermissionSessionStandingEntry[];
  pending: PendingPermissionView[];
}

export interface PreApprovalState {
  preApprovable: PermissionDefinition[];
  protectedActions: PermissionDefinition[];
  preApproved: string[];
}

export type PermissionKind = "capability" | "protected_location" | "protected_action";
export interface PermissionDefinition {
  key: string;
  label: string;
  description: string;
  kind: PermissionKind;
  validPolicies: ProtectedPolicy[];
}

// SEC-POLICY-001B: protected-boundary policy.
export type ProtectedPolicy = "prompt" | "always_allow" | "read_only" | "always_deny";
export type ProtectedCustomKind = "file" | "folder";

export interface ProtectedPolicyOption {
  value: ProtectedPolicy;
  label: string;
}

export interface ProtectedBuiltinBoundary {
  key: string;
  label: string;
  policy: ProtectedPolicy;
  kind: PermissionKind;
  description: string;
  validPolicies: ProtectedPolicy[];
}

export interface ProtectedCustomEntry {
  id: string;
  path: string;
  kind: ProtectedCustomKind;
  policy: ProtectedPolicy;
}

export interface ProtectedPolicyStateView {
  states: ProtectedPolicyOption[];
  builtins: ProtectedBuiltinBoundary[];
  custom: ProtectedCustomEntry[];
}

const DEFAULT_PROTECTED_POLICY_STATE: ProtectedPolicyStateView = {
  states: [
    { value: "prompt", label: "Prompt for permission" },
    { value: "always_allow", label: "Always allow" },
    { value: "read_only", label: "Read only" },
    { value: "always_deny", label: "Always deny" },
  ],
  builtins: [],
  custom: [],
};



function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}


export async function permissionGetState(sessionId?: string | null): Promise<PermissionStateSnapshot> {
  try {
    return await invoke<PermissionStateSnapshot>(PERMISSION_COMMANDS.getState, { sessionId: sessionId ?? null });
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

export async function permissionRevokeSessionStanding(
  grantKey: string,
  sessionId: string,
): Promise<PermissionRespondResult> {
  try {
    return await invoke<PermissionRespondResult>(PERMISSION_COMMANDS.revokeSessionStanding, { grantKey, sessionId });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return { success: true, degraded: false, reason: null, decision: "revoke" };
  }
}

// Record that the user acknowledged a permission-broker integrity incident. The
// broker stays untrusted — this only quiets the banner's call-to-action. There is
// deliberately no renderer-invocable broker-recovery command (recovery is a
// security-authority action reserved for a future confirmed security-UI flow).
export async function permissionAcknowledgeTamper(): Promise<PermissionSecurityState> {
  try {
    return await invoke<PermissionSecurityState>(PERMISSION_COMMANDS.acknowledgeTamper);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return { mode: "healthy", degraded: false, degradedReason: null, tamperActive: false };
  }
}


export async function autonomousGetPreApproval(): Promise<PreApprovalState> {
  try {
    return await invoke<PreApprovalState>(PERMISSION_COMMANDS.getPreApproval);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return {
      preApprovable: [],
      protectedActions: [],
      preApproved: [],
    };
  }
}

export async function autonomousSetPreApproval(preApproved: string[]): Promise<PreApprovalState> {
  try {
    return await invoke<PreApprovalState>(PERMISSION_COMMANDS.setPreApproval, { preApproved });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    const current = await autonomousGetPreApproval();
    const allowed = new Set(current.preApprovable.map((definition) => definition.key));
    return { ...current, preApproved: preApproved.filter((item) => allowed.has(item)) };
  }
}

// In-memory fallback so the panel is usable in the non-Tauri dev shell.
let mockProtectedPolicy: ProtectedPolicyStateView = {
  ...DEFAULT_PROTECTED_POLICY_STATE,
  builtins: DEFAULT_PROTECTED_POLICY_STATE.builtins.map((entry) => ({ ...entry })),
  custom: [],
};

export async function protectedPolicyGetState(): Promise<ProtectedPolicyStateView> {
  try {
    return await invoke<ProtectedPolicyStateView>(PERMISSION_COMMANDS.protectedPolicyGetState);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return mockProtectedPolicy;
  }
}

export async function protectedPolicySetBuiltin(
  key: string,
  policy: ProtectedPolicy,
): Promise<ProtectedPolicyStateView> {
  try {
    return await invoke<ProtectedPolicyStateView>(PERMISSION_COMMANDS.protectedPolicySetBuiltin, {
      key,
      policy,
    });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    mockProtectedPolicy = {
      ...mockProtectedPolicy,
      builtins: mockProtectedPolicy.builtins.map((entry) =>
        entry.key === key ? { ...entry, policy } : entry,
      ),
    };
    return mockProtectedPolicy;
  }
}

export async function protectedPolicySetCustomEntries(
  entries: ProtectedCustomEntry[],
): Promise<ProtectedPolicyStateView> {
  try {
    return await invoke<ProtectedPolicyStateView>(
      PERMISSION_COMMANDS.protectedPolicySetCustomEntries,
      { entries },
    );
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    mockProtectedPolicy = {
      ...mockProtectedPolicy,
      custom: entries.filter((entry) => entry.id.trim() !== "" && entry.path.trim() !== ""),
    };
    return mockProtectedPolicy;
  }
}
