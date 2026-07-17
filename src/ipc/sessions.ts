import { invoke } from "../diagnostics/transitionInstrumentation";
import type { EditPolicy } from "./codeMode";
import type { ChatTimelineMessage } from "../stores/chatHistoryStore";
import type { InteractionMode } from "../stores/chatHistoryStore";

export const SESSION_COMMANDS = {
  create: "create_session",
  load: "load_session",
  save: "save_session",
  list: "list_sessions",
  listProjects: "list_projects",
  addProject: "add_project",
  updateOrganization: "update_session_organization",
  discardEmpty: "discard_empty_session",
  delete: "delete_session",
  deleteAll: "delete_all_sessions",
  listTrash: "list_trashed_sessions",
  restoreTrash: "restore_trashed_session",
  permanentDeleteTrash: "permanently_delete_trashed_session",
  emptyTrash: "empty_session_trash",
  getTrashSettings: "get_session_trash_settings",
  setTrashSettings: "set_session_trash_settings",
  runTrashAutoPurge: "run_session_trash_auto_purge",
  inferTitle: "infer_session_title",} as const;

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
  editPolicy?: EditPolicy | null;
  sessionGoal?: string | null;
  pinned?: boolean;
  archived?: boolean;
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
  editPolicy?: EditPolicy | null;
  sessionGoal?: string | null;
  pinned?: boolean;
  archived?: boolean;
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
  editPolicy?: EditPolicy | null;
  pinned: boolean;
  archived: boolean;
}

export interface ProjectRecord {
  workspaceRoot: string;
  createdAt: string;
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

export interface TrashSessionMetadata {
  trashId: string;
  fileName: string;
  sessionId: string;
  createdAt: string;
  updatedAt: string;
  deletedAt: string;
  messageCount: number;
  preview: string;
  title: string;
  tokenCount: number;
  contextSize: number;
  interactionMode: InteractionMode;
  workspaceRoot?: string | null;
  editPolicy?: EditPolicy | null;
  sizeBytes: number;
  approximateSize: string;
  trashPath: string;
}

export interface SessionTrashSettings {
  autoPurgeEnabled: boolean;
  autoPurgeDays: 7 | 30 | 90;
}

export interface RestoreTrashSessionResult {
  trashId: string;
  sessionId: string;
  restored: boolean;
  sessionPath: string;
}

export interface PermanentDeleteSessionResult {
  trashId: string;
  deleted: boolean;
  snapshotId?: string | null;
}

export interface EmptySessionTrashResult {
  deletedCount: number;
  trashIds: string[];
  snapshotId?: string | null;
}

export interface AutoPurgeSessionTrashResult {
  settings: SessionTrashSettings;
  purgedCount: number;
  trashIds: string[];
  snapshotId?: string | null;
}





function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

async function fetchDevSessionJson<T>(path: string, init?: RequestInit): Promise<T> {
  const response = await fetch(path, {
    cache: "no-store",
    ...init,
    headers: {
      ...(init?.body ? { "content-type": "application/json" } : {}),
      ...init?.headers,
    },
  });
  if (!response.ok) throw new Error(`Session fallback unavailable: ${path}`);
  return response.json() as Promise<T>;
}

export interface SessionTitleInference {
  title: string;
}

/** TITLE-GEN-001: model-generated session title from the first exchange. Runs
 * as a background generation on the backend (no context-meter side effects).
 * Rejects when the model produces nothing usable — callers keep the derived
 * first-message title. */
export async function inferSessionTitle(
  userText: string,
  assistantText: string,
): Promise<SessionTitleInference> {
  return invoke<SessionTitleInference>(SESSION_COMMANDS.inferTitle, { userText, assistantText });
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

export async function listProjects(): Promise<ProjectRecord[]> {
  try {
    return await invoke<ProjectRecord[]>(SESSION_COMMANDS.listProjects);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return [];
  }
}

export function addProject(workspaceRoot: string): Promise<ProjectRecord> {
  return invoke<ProjectRecord>(SESSION_COMMANDS.addProject, { workspaceRoot });
}

export async function pickProjectRootFolder(): Promise<string | null> {
  if (!hasTauriRuntime()) return null;
  const picked = await invoke<string | string[] | null>("plugin:dialog|open", {
    options: { directory: true, multiple: false, title: "Add project folder" },
  });
  return Array.isArray(picked) ? picked[0] ?? null : picked;
}

export interface SessionOrganizationUpdate {
  sessionId: string;
  title?: string;
  workspaceRoot?: string | null;
  setWorkspaceRoot?: boolean;
  pinned?: boolean;
  archived?: boolean;
}

export function updateSessionOrganization(
  update: SessionOrganizationUpdate,
): Promise<SessionMetadata> {
  return invoke<SessionMetadata>(SESSION_COMMANDS.updateOrganization, { update });
}

export function discardEmptySession(sessionId: string): Promise<boolean> {
  return invoke<boolean>(SESSION_COMMANDS.discardEmpty, { sessionId });
}

export async function deleteSession(sessionId: string): Promise<DeleteSessionResult> {
  return invoke<DeleteSessionResult>(SESSION_COMMANDS.delete, { sessionId });
}

export async function deleteAllSessions(): Promise<DeleteAllSessionsResult> {
  return invoke<DeleteAllSessionsResult>(SESSION_COMMANDS.deleteAll);
}

export async function listTrashedSessions(): Promise<TrashSessionMetadata[]> {
  try {
    return await invoke<TrashSessionMetadata[]>(SESSION_COMMANDS.listTrash);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevSessionJson<TrashSessionMetadata[]>("/__codedweller/session-trash");
  }
}

export async function restoreTrashedSession(trashId: string): Promise<RestoreTrashSessionResult> {
  try {
    return await invoke<RestoreTrashSessionResult>(SESSION_COMMANDS.restoreTrash, { trashId });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevSessionJson<RestoreTrashSessionResult>("/__codedweller/session-trash/restore", {
      method: "POST",
      body: JSON.stringify({ trashId }),
    });
  }
}

export async function permanentlyDeleteTrashedSession(
  trashId: string,
  options: { forceSnapshotFailure?: boolean } = {},
): Promise<PermanentDeleteSessionResult> {
  try {
    return await invoke<PermanentDeleteSessionResult>(SESSION_COMMANDS.permanentDeleteTrash, {
      trashId,
      forceSnapshotFailure: options.forceSnapshotFailure ?? false,
    });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevSessionJson<PermanentDeleteSessionResult>("/__codedweller/session-trash/permanent-delete", {
      method: "POST",
      body: JSON.stringify({ trashId, forceSnapshotFailure: options.forceSnapshotFailure ?? false }),
    });
  }
}

export async function emptySessionTrash(confirm: boolean): Promise<EmptySessionTrashResult> {
  try {
    return await invoke<EmptySessionTrashResult>(SESSION_COMMANDS.emptyTrash, { confirm });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevSessionJson<EmptySessionTrashResult>("/__codedweller/session-trash/empty", {
      method: "POST",
      body: JSON.stringify({ confirm }),
    });
  }
}

export async function getSessionTrashSettings(): Promise<SessionTrashSettings> {
  try {
    return await invoke<SessionTrashSettings>(SESSION_COMMANDS.getTrashSettings);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevSessionJson<SessionTrashSettings>("/__codedweller/session-trash/settings");
  }
}

export async function setSessionTrashSettings(
  autoPurgeEnabled: boolean,
  autoPurgeDays: 7 | 30 | 90,
): Promise<SessionTrashSettings> {
  try {
    return await invoke<SessionTrashSettings>(SESSION_COMMANDS.setTrashSettings, {
      autoPurgeEnabled,
      autoPurgeDays,
    });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevSessionJson<SessionTrashSettings>("/__codedweller/session-trash/settings", {
      method: "POST",
      body: JSON.stringify({ autoPurgeEnabled, autoPurgeDays }),
    });
  }
}

export async function runSessionTrashAutoPurge(): Promise<AutoPurgeSessionTrashResult> {
  try {
    return await invoke<AutoPurgeSessionTrashResult>(SESSION_COMMANDS.runTrashAutoPurge);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevSessionJson<AutoPurgeSessionTrashResult>("/__codedweller/session-trash/auto-purge", {
      method: "POST",
    });
  }
}

