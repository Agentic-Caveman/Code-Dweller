import { invoke } from "../diagnostics/transitionInstrumentation";

export const CONTAINMENT_COMMANDS = {
  getState: "containment_get_state",
  setEnabled: "containment_set_enabled",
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
  schema: number;
  enabled: boolean;
  revision: number;
  updatedAt?: string | null;
}

export function containmentGetState(): Promise<ContainmentState> {
  return invoke<ContainmentState>(CONTAINMENT_COMMANDS.getState);
}

export function containmentSetEnabled(enabled: boolean): Promise<ContainmentState> {
  return invoke<ContainmentState>(CONTAINMENT_COMMANDS.setEnabled, { enabled });
}
