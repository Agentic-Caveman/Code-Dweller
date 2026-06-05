import { invoke } from "../diagnostics/transitionInstrumentation";

export const CONSOLE_OUTPUT_EVENT_NAME = "console-output";

export const CONSOLE_COMMANDS = {
  getPreferences: "console_get_preferences",
  setPreferences: "console_set_preferences",
  state: "console_state_snapshot",
  start: "console_start",
  write: "console_write",
  submit: "console_submit_command",
  resize: "console_resize",
  stop: "console_stop",
  runProbe: "console_run_probe",
} as const;

export type ConsoleShell = "powerShell" | "wslBash";

export interface ConsolePreferences {
  shell: ConsoleShell;
  wslEnabled: boolean;
  dockMode: "docked" | "detached";
}

export interface ConsoleStartInput {
  shell?: ConsoleShell | null;
  cwd?: string | null;
  cols?: number;
  rows?: number;
}

export interface ConsoleWriteInput {
  data: string;
}

export interface ConsoleSubmitInput {
  command: string;
}

export interface ConsoleResizeInput {
  cols: number;
  rows: number;
}

export interface ConsoleCommandRecord {
  id: string;
  command: string;
  cwd: string;
  shell: ConsoleShell;
  exitCode: number | null;
  startedAt: string;
  completedAt: string | null;
  origin: string;
}

export interface ConsoleStateSnapshot {
  running: boolean;
  sessionId: string | null;
  shell: ConsoleShell;
  requestedShell: ConsoleShell;
  wslEnabled: boolean;
  fallbackReason: string | null;
  cwd: string;
  output: string;
  commands: ConsoleCommandRecord[];
}

export interface ConsoleProbeSummary {
  chunk: "T-25" | string;
  dataRoot: string;
  consoleOpensDocked: boolean;
  shortcutBindingRendered: boolean;
  popoutAlwaysOnTop: boolean;
  interactivePowerShell: boolean;
  streamedOutput: boolean;
  exitCodeCaptured: boolean;
  wslOptInDefaultOff: boolean;
  wslSelectionRequiresOptIn: boolean;
  wslFallbackPowerShell: boolean;
  wslAvailable: boolean;
  wslBashWorksWhenAvailableAndOptedIn: boolean;
  userCommandsEmitExecutionEvents: boolean;
  agentRunCommandDistinct: boolean;
  sharedWorkingDirectory: boolean;
  positionPreferenceUsesStore: boolean;
  agentCommandsStillPermissionGated: boolean;
  browserDomConfirmed: boolean;
  timestamp: string;
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

async function fetchJson<T>(path: string): Promise<T> {
  const response = await fetch(path, { cache: "no-store" });
  if (!response.ok) throw new Error(`${path} returned HTTP ${response.status}`);
  return response.json() as Promise<T>;
}

export async function consoleGetPreferences(): Promise<ConsolePreferences> {
  if (hasTauriRuntime()) return invoke<ConsolePreferences>(CONSOLE_COMMANDS.getPreferences);
  return fetchJson<ConsolePreferences>("/__codedweller/console-preferences");
}

export async function consoleSetPreferences(preferences: ConsolePreferences): Promise<ConsolePreferences> {
  if (hasTauriRuntime()) return invoke<ConsolePreferences>(CONSOLE_COMMANDS.setPreferences, { preferences });
  const response = await fetch("/__codedweller/console-preferences", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify(preferences),
  });
  if (!response.ok) throw new Error(`console preferences returned HTTP ${response.status}`);
  return response.json() as Promise<ConsolePreferences>;
}

export async function consoleStateSnapshot(): Promise<ConsoleStateSnapshot> {
  if (hasTauriRuntime()) return invoke<ConsoleStateSnapshot>(CONSOLE_COMMANDS.state);
  return fetchJson<ConsoleStateSnapshot>("/__codedweller/console-state");
}

export async function consoleStart(input?: ConsoleStartInput): Promise<ConsoleStateSnapshot> {
  if (hasTauriRuntime()) return invoke<ConsoleStateSnapshot>(CONSOLE_COMMANDS.start, { input });
  return consoleStateSnapshot();
}

export async function consoleWrite(input: ConsoleWriteInput): Promise<void> {
  if (hasTauriRuntime()) return invoke<void>(CONSOLE_COMMANDS.write, { input });
}

export async function consoleSubmitCommand(input: ConsoleSubmitInput): Promise<ConsoleCommandRecord> {
  if (hasTauriRuntime()) return invoke<ConsoleCommandRecord>(CONSOLE_COMMANDS.submit, { input });
  return {
    id: `dev-console-command-${Date.now()}`,
    command: input.command,
    cwd: "",
    shell: "powerShell",
    exitCode: null,
    startedAt: new Date().toISOString(),
    completedAt: null,
    origin: "user-console",
  };
}

export async function consoleResize(input: ConsoleResizeInput): Promise<void> {
  if (hasTauriRuntime()) return invoke<void>(CONSOLE_COMMANDS.resize, { input });
}

export async function consoleStop(): Promise<ConsoleStateSnapshot> {
  if (hasTauriRuntime()) return invoke<ConsoleStateSnapshot>(CONSOLE_COMMANDS.stop);
  return consoleStateSnapshot();
}

export async function consoleRunProbe(): Promise<ConsoleProbeSummary> {
  if (hasTauriRuntime()) return invoke<ConsoleProbeSummary>(CONSOLE_COMMANDS.runProbe);
  return fetchJson<ConsoleProbeSummary>("/__codedweller/console-verification-state");
}

export async function fetchConsoleProbeState(): Promise<ConsoleProbeSummary | null> {
  try {
    return await fetchJson<ConsoleProbeSummary>("/__codedweller/console-verification-state");
  } catch {
    return null;
  }
}
