import { invoke } from "../diagnostics/transitionInstrumentation";

export const MCP_STATE_EVENT = "mcp-state-changed";

export const MCP_COMMANDS = {
  getState: "mcp_get_state",
  upsertServer: "mcp_upsert_server",
  removeServer: "mcp_remove_server",
  setEnabled: "mcp_set_enabled",
  connect: "mcp_connect",
  disconnect: "mcp_disconnect",
  preflight: "mcp_preflight",
} as const;

export type McpTransport = "stdio" | "http";

export interface McpServerConfig {
  id: string;
  name: string;
  transport: McpTransport;
  command: string;
  args: string[];
  env: Record<string, string>;
  url: string;
  enabled: boolean;
}

export interface McpToolInfo {
  name: string;
  fullName: string;
  description: string;
}

export interface McpInstallSuggestion {
  label: string;
  wingetId: string;
  /** Ready to submit into the built-in console verbatim. */
  consoleCommand: string;
}

export interface McpPreflightReport {
  binary: string;
  runtime: string | null;
  found: boolean;
  resolvedPath: string | null;
  install: McpInstallSuggestion | null;
  note: string;
}

export type McpServerStatus =
  | "disconnected"
  | "connecting"
  | "connected"
  | "error"
  | string;

export interface McpServerSnapshot {
  config: McpServerConfig;
  status: McpServerStatus;
  error: string | null;
  serverInfo: string | null;
  tools: McpToolInfo[];
  preflight: McpPreflightReport | null;
}

export interface McpUpsertInput {
  /** Empty for a new server; the id is derived from the name. */
  id: string;
  name: string;
  transport: McpTransport;
  command: string;
  args: string[];
  env: Record<string, string>;
  url: string;
  enabled: boolean;
}

export async function mcpGetState(): Promise<McpServerSnapshot[]> {
  return invoke<McpServerSnapshot[]>(MCP_COMMANDS.getState);
}

export async function mcpUpsertServer(input: McpUpsertInput): Promise<McpServerSnapshot[]> {
  return invoke<McpServerSnapshot[]>(MCP_COMMANDS.upsertServer, { input });
}

export async function mcpRemoveServer(id: string): Promise<McpServerSnapshot[]> {
  return invoke<McpServerSnapshot[]>(MCP_COMMANDS.removeServer, { id });
}

export async function mcpSetEnabled(id: string, enabled: boolean): Promise<McpServerSnapshot[]> {
  return invoke<McpServerSnapshot[]>(MCP_COMMANDS.setEnabled, { id, enabled });
}

export async function mcpConnect(id: string): Promise<McpServerSnapshot[]> {
  return invoke<McpServerSnapshot[]>(MCP_COMMANDS.connect, { id });
}

export async function mcpDisconnect(id: string): Promise<McpServerSnapshot[]> {
  return invoke<McpServerSnapshot[]>(MCP_COMMANDS.disconnect, { id });
}

export async function mcpPreflight(command: string): Promise<McpPreflightReport> {
  return invoke<McpPreflightReport>(MCP_COMMANDS.preflight, { command });
}
