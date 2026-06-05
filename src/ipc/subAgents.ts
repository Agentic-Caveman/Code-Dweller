import { invoke } from "../diagnostics/transitionInstrumentation";

export const SUB_AGENT_COMMANDS = {
  snapshot: "sub_agent_snapshot",} as const;

export type AgentLaneStatus = "active" | "pending_review" | "completed" | "failed_review" | "blocked";

export interface AgentLaneRecord {
  agentId: string;
  soulId: string;
  soulLabel: string;
  taskId: string;
  status: AgentLaneStatus;
  collapsed: boolean;
}

export interface SubAgentSnapshot {
  tasks: unknown[];
  lanes: AgentLaneRecord[];
  phaseRegistry?: unknown | null;
  parentTaskId?: string | null;
  planSummary?: string | null;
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

export async function subAgentSnapshot(): Promise<SubAgentSnapshot> {
  if (hasTauriRuntime()) return invoke<SubAgentSnapshot>(SUB_AGENT_COMMANDS.snapshot);
  return fetchJson<SubAgentSnapshot>("/__codedweller/sub-agent-state");
}

