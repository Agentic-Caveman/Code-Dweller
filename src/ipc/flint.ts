import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { invoke } from "../diagnostics/transitionInstrumentation";

/** WS-D airlock: a typed capability request emitted when the agent invoked a
 *  registry-recognized external command that has no grant yet. */
export const FLINT_CAPABILITY_REQUEST_EVENT = "flint-capability-request";

export type FlintCapabilityRequest = {
  command: string;
  category: string;
  risk: string;
  wingetId?: string | null;
  kind: "new" | "missing" | "changed" | "invalid";
  approvedPath?: string | null;
  detail: string;
};

export type FlintCapabilityGrantReport = {
  command: string;
  granted: boolean;
  executable: string | null;
  detail: string;
};

export type FlintCapabilityEntry = {
  command: string;
  executable: string | null;
  method: string | null;
  deniedReason: string | null;
  health: "ready" | "missing" | "changed" | "invalid" | "denied";
  detail: string | null;
};

export type FlintCapabilityScanEntry = {
  command: string;
  executable: string | null;
};

export type FlintCapabilityApproval = {
  command: string;
  executable: string;
  source: "automatic" | "manual";
};

export async function listenFlintCapabilityRequests(
  handler: (request: FlintCapabilityRequest) => void,
): Promise<UnlistenFn> {
  return listen<FlintCapabilityRequest>(FLINT_CAPABILITY_REQUEST_EVENT, (event) =>
    handler(event.payload),
  );
}

/** Resolve the command from the (registry-refreshed) PATH and pin it. */
export async function flintCapabilityGrant(
  command: string,
  method: "path-grant" | "winget-grant" = "path-grant",
  executable?: string | null,
): Promise<FlintCapabilityGrantReport> {
  return invoke<FlintCapabilityGrantReport>("flint_capability_grant", {
    command,
    method,
    executable: executable ?? null,
  });
}

export async function flintCapabilityScan(): Promise<FlintCapabilityScanEntry[]> {
  return invoke<FlintCapabilityScanEntry[]>("flint_capability_scan");
}

export async function flintCapabilityInitialize(approvals: FlintCapabilityApproval[]): Promise<void> {
  await invoke("flint_capability_initialize", { approvals });
}

export async function flintCapabilityDenyAlways(command: string, reason: string): Promise<void> {
  await invoke("flint_capability_deny_always", { command, reason });
}

export async function flintCapabilityList(): Promise<FlintCapabilityEntry[]> {
  return invoke<FlintCapabilityEntry[]>("flint_capability_list");
}

/** The same winget remediation string the MCP runtime preflight uses. */
export function flintWingetConsoleCommand(wingetId: string): string {
  return `winget install --id ${wingetId} -e --accept-source-agreements --accept-package-agreements`;
}
