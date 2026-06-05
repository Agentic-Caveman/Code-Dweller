import { invoke } from "../diagnostics/transitionInstrumentation";

export const COMMANDS = {
  ping: "ping",
  pingFailForVerification: "ping_fail_for_verification",
  panelGetRuntimePaths: "panel_get_runtime_paths",
  panelRecordProbe: "panel_record_probe",
} as const;

export type CommandName = (typeof COMMANDS)[keyof typeof COMMANDS];
export type Pong = "pong";

export interface CommandError {
  code: string;
  message: string;
}

export interface PanelRuntimePaths {
  dataRoot: string;
  panelStorePath: string;
}

export interface PanelProbeSummary {
  chunk: "T-02b";
  dataRoot: string;
  panelStorePath: string;
  dockFirstHeader: boolean;
  noThinkInComposer: boolean;
  incognitoInComposer: boolean;
  anchoredTaskBoard: boolean;
  detachedAlwaysOnTop: boolean;
  positionPersisted: boolean;
  panels: unknown;
  timestamp: string;
}

/**
 * V3 invoke pattern:
 * - Frontend code imports typed wrappers from this module instead of scattering invoke calls.
 * - Rust owns privileged behavior through typed Tauri commands, not string IPC channels.
 * - Command failures serialize as { code, message } and are handled by code.
 */
export async function ping(): Promise<Pong> {
  return invoke<Pong>(COMMANDS.ping);
}

export async function pingFailForVerification(): Promise<never> {
  return invoke<never>(COMMANDS.pingFailForVerification);
}

export async function panelGetRuntimePaths(): Promise<PanelRuntimePaths> {
  return invoke<PanelRuntimePaths>(COMMANDS.panelGetRuntimePaths);
}

export async function panelRecordProbe(summary: PanelProbeSummary): Promise<void> {
  return invoke<void>(COMMANDS.panelRecordProbe, { summary });
}
