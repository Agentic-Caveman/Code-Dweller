import { invoke } from "../diagnostics/transitionInstrumentation";

export const CONTAINMENT_COMMANDS = {
  getState: "containment_get_state",
  setEnabled: "containment_set_enabled",
  setShell: "integrated_shell_set",
} as const;

/**
 * The durable Containment setting.
 *
 * Containment controls the dedicated Windows restricted-execution backend
 * (dedicated account, restricted token, ACL projection/reconciliation, runtime
 * facade). It is deliberately separate from workspace **isolation**, which only
 * decides where work happens.
 */
export interface ContainmentState {
  integratedShell?: IntegratedShell;
  wslDistribution?: string | null;
  schema: number;
  enabled: boolean;
  revision: number;
  updatedAt?: string | null;
}

export type IntegratedShell = "flint" | "powershell" | "wsl2";

export interface WslDistribution { name: string; isDefault: boolean; version: number; suitable: boolean }
export function integratedShellDistributions(): Promise<WslDistribution[]> {
  return invoke<WslDistribution[]>("integrated_shell_distributions");
}

export function integratedShellSet(shell: IntegratedShell, wslDistribution?: string | null): Promise<ContainmentState> {
  return invoke<ContainmentState>(CONTAINMENT_COMMANDS.setShell, { shell, wslDistribution: wslDistribution ?? null });
}

export function containmentGetState(): Promise<ContainmentState> {
  return invoke<ContainmentState>(CONTAINMENT_COMMANDS.getState);
}

export function containmentSetEnabled(enabled: boolean): Promise<ContainmentState> {
  return invoke<ContainmentState>(CONTAINMENT_COMMANDS.setEnabled, { enabled });
}
