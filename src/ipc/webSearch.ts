import { invoke } from "../diagnostics/transitionInstrumentation";

export interface WebSearchIntegrationState {
  id: "brave";
  connected: boolean;
  account?: string | null;
  error?: string | null;
}

export async function getBraveState(): Promise<WebSearchIntegrationState> {
  return invoke<WebSearchIntegrationState>("brave_get_state");
}

export async function connectBrave(apiKey: string): Promise<WebSearchIntegrationState> {
  return invoke<WebSearchIntegrationState>("brave_connect", { request: { apiKey } });
}

export async function disconnectBrave(): Promise<WebSearchIntegrationState> {
  return invoke<WebSearchIntegrationState>("brave_disconnect");
}
