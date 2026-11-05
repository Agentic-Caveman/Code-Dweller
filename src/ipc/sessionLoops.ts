import { invoke } from "../diagnostics/transitionInstrumentation";

export interface SessionLoopRecord {
  id: string;
  sessionId: string;
  prompt: string;
  intervalCount: number;
  intervalUnit: "minutes" | "hours" | "days";
  enabled: boolean;
  nextRunAt: string;
  createdAt: string;
}

export interface SessionLoopMutationResult {
  ok: boolean;
  loopId?: string | null;
  reason?: string | null;
}

export function sessionLoopCreate(input: {
  sessionId: string;
  prompt: string;
  intervalCount: number;
  intervalUnit: "minutes" | "hours" | "days";
}): Promise<SessionLoopMutationResult> {
  return invoke("session_loop_create", { input });
}

export function sessionLoopList(sessionId: string): Promise<SessionLoopRecord[]> {
  return invoke("session_loop_list", { sessionId });
}

export function sessionLoopStop(sessionId: string, loopId: string): Promise<SessionLoopMutationResult> {
  return invoke("session_loop_stop", { sessionId, loopId });
}
