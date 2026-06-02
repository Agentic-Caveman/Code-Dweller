import { invoke } from "@tauri-apps/api/core";
import type { ChatTimelineMessage } from "../stores/chatStore";
import type { InteractionMode } from "../stores/chatStore";

export const SESSION_COMMANDS = {
  create: "create_session",
  load: "load_session",
  save: "save_session",
  list: "list_sessions",
  delete: "delete_session",
  deleteAll: "delete_all_sessions",
  recordProbe: "session_record_probe",
} as const;

export interface SessionData {
  sessionId: string;
  createdAt: string;
  updatedAt: string;
  messages: ChatTimelineMessage[];
  tokenCount: number;
  contextSize: number;
  compactBoundaryMessageCount: number;
  title: string;
  interactionMode: InteractionMode;
  workspaceRoot?: string | null;
}

export interface SessionSaveInput {
  sessionId: string;
  messages: ChatTimelineMessage[];
  tokenCount: number;
  contextSize: number;
  compactBoundaryMessageCount: number;
  title: string;
  interactionMode: InteractionMode;
  workspaceRoot?: string | null;
}

export interface SessionMetadata {
  sessionId: string;
  createdAt: string;
  updatedAt: string;
  messageCount: number;
  preview: string;
  title: string;
  tokenCount: number;
  contextSize: number;
  interactionMode: InteractionMode;
  workspaceRoot?: string | null;
}

export interface DeleteSessionResult {
  sessionId: string;
  deleted: boolean;
  trashPath?: string | null;
}

export interface DeleteAllSessionsResult {
  deletedCount: number;
  trashPaths: string[];
}

export interface SessionProbeSummary {
  chunk: "T-09";
  dataRoot?: string | null;
  createdSessionFile: boolean;
  persistsAcrossRestart: boolean;
  sessionListRendersWithTimestamps: boolean;
  loadRestoresFullHistory: boolean;
  deleteWorksWithConfirmation: boolean;
  deleteAllWorksWithConfirmation: boolean;
  tokenCounterRebasedOnSwitch: boolean;
  titleStoredWithSession: boolean;
  flatJsonFiles: boolean;
  zeroWindowBridgeCalls: boolean;
  typedCommandsOnly: boolean;
  sessionId: string;
  messageCount: number;
  timestamp?: string | null;
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

async function fetchDevSessionJson<T>(path: string): Promise<T> {
  const response = await fetch(path, { cache: "no-store" });
  if (!response.ok) throw new Error(`Session fallback unavailable: ${path}`);
  return response.json() as Promise<T>;
}

export async function createSession(): Promise<SessionData> {
  return invoke<SessionData>(SESSION_COMMANDS.create);
}

export async function loadSession(sessionId: string): Promise<SessionData> {
  try {
    return await invoke<SessionData>(SESSION_COMMANDS.load, { sessionId });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevSessionJson<SessionData>(`/__codedweller/session/${encodeURIComponent(sessionId)}`);
  }
}

export async function saveSession(session: SessionSaveInput): Promise<SessionData> {
  return invoke<SessionData>(SESSION_COMMANDS.save, { session });
}

export async function listSessions(): Promise<SessionMetadata[]> {
  try {
    return await invoke<SessionMetadata[]>(SESSION_COMMANDS.list);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevSessionJson<SessionMetadata[]>("/__codedweller/session-list");
  }
}

export async function deleteSession(sessionId: string): Promise<DeleteSessionResult> {
  return invoke<DeleteSessionResult>(SESSION_COMMANDS.delete, { sessionId });
}

export async function deleteAllSessions(): Promise<DeleteAllSessionsResult> {
  return invoke<DeleteAllSessionsResult>(SESSION_COMMANDS.deleteAll);
}

export async function recordSessionProbeSummary(
  summary: SessionProbeSummary,
): Promise<SessionProbeSummary> {
  return invoke<SessionProbeSummary>(SESSION_COMMANDS.recordProbe, { summary });
}
