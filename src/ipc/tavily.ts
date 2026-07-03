import { invoke } from "../diagnostics/transitionInstrumentation";

export const TAVILY_COMMANDS = {
  getState: "tavily_get_state",
  connect: "tavily_connect",
  disconnect: "tavily_disconnect",
} as const;

export interface TavilyIntegrationState {
  id: "tavily";
  connected: boolean;
  account?: string | null;
  error?: string | null;
}

export interface TavilyConnectRequest {
  apiKey: string;
}

export async function getTavilyState(): Promise<TavilyIntegrationState> {
  return invoke<TavilyIntegrationState>(TAVILY_COMMANDS.getState);
}

export async function connectTavily(request: TavilyConnectRequest): Promise<TavilyIntegrationState> {
  return invoke<TavilyIntegrationState>(TAVILY_COMMANDS.connect, { request });
}

export async function disconnectTavily(): Promise<TavilyIntegrationState> {
  return invoke<TavilyIntegrationState>(TAVILY_COMMANDS.disconnect);
}
