/** Mirrors `session_migrations::SESSION_SCHEMA_VERSION`. v3 (four-mode F1)
 * adds the backend-owned `workspacePolicy`/`workspaceAssignment` envelopes.
 * The renderer never authors or rewrites them: the backend migration writes
 * the policy, and renderer saves cannot name either field. */
export const SESSION_SCHEMA_VERSION = 3;

export interface SessionMigrationResult {
  value: Record<string, unknown>;
  changed: boolean;
}

function stableProjectId(workspaceRoot: string): string {
  // FNV-1a keeps the migration deterministic without using a random UUID. A
  // second load therefore produces byte-identical session JSON.
  let hash = 0x811c9dc5;
  for (const char of workspaceRoot.trim().replace(/\\/g, "/")) {
    hash ^= char.codePointAt(0) ?? 0;
    hash = Math.imul(hash, 0x01000193) >>> 0;
  }
  return `project-${hash.toString(16).padStart(8, "0")}`;
}

function cloneRecord(input: Record<string, unknown>): Record<string, unknown> {
  return JSON.parse(JSON.stringify(input)) as Record<string, unknown>;
}

function moveKey(record: Record<string, unknown>, from: string, to: string): boolean {
  if (record[to] !== undefined || record[from] === undefined) return false;
  record[to] = record[from];
  delete record[from];
  return true;
}

function migrateRetiredViewportPanel(record: Record<string, unknown>): boolean {
  const migratePanelEnvelope = (candidate: unknown): boolean => {
    if (!candidate || typeof candidate !== "object" || Array.isArray(candidate)) return false;
    const envelope = candidate as Record<string, unknown>;
    let changed = false;

    // Older records used panelState.viewport directly; newer records wrap the
    // panel map under panelState.panels. Accept both so retiring the viewport
    // does not silently throw away a user's open Code surface.
    const panelMapCandidate =
      envelope.panels && typeof envelope.panels === "object" && !Array.isArray(envelope.panels)
        ? envelope.panels
        : envelope;
    const panels = panelMapCandidate as Record<string, unknown>;
    if (panels.viewport !== undefined) {
      if (panels.files === undefined) panels.files = panels.viewport;
      delete panels.viewport;
      changed = true;
    }

    if (Array.isArray(envelope.dockOrder)) {
      const next: unknown[] = [];
      for (const panelId of envelope.dockOrder) {
        const mapped = panelId === "viewport" ? "files" : panelId;
        if (!next.includes(mapped)) next.push(mapped);
      }
      if (JSON.stringify(next) !== JSON.stringify(envelope.dockOrder)) {
        envelope.dockOrder = next;
        changed = true;
      }
    }
    return changed;
  };

  return migratePanelEnvelope(record.panelState) || migratePanelEnvelope(record.panels);
}

export function migrateSessionRecord(input: Record<string, unknown>): SessionMigrationResult {
  if (!input || typeof input !== "object" || Array.isArray(input)) {
    throw new Error("Session record must be an object");
  }
  const value = cloneRecord(input);
  const rawVersion = value.schemaVersion ?? value.schema_version ?? 0;
  const version = typeof rawVersion === "number" && Number.isInteger(rawVersion) ? rawVersion : 0;
  if (version > SESSION_SCHEMA_VERSION) throw new Error(`Session schema ${version} is newer than supported ${SESSION_SCHEMA_VERSION}`);

  let changed = false;
  const rawPermissionMode = typeof value.permissionMode === "string" ? value.permissionMode.trim().toLowerCase() : "ask";
  const permissionMode = rawPermissionMode === "autonomous" || rawPermissionMode === "fafo" ? rawPermissionMode : "ask";
  if (value.permissionMode !== permissionMode) {
    value.permissionMode = permissionMode;
    changed = true;
  }
  changed = migrateRetiredViewportPanel(value) || changed;
  if (version === SESSION_SCHEMA_VERSION) return { value, changed };
  for (const [from, to] of [
    ["session_id", "sessionId"],
    ["workspace_root", "workspaceRoot"],
    ["project_id", "projectId"],
    ["model_id", "modelId"],
    ["model_route", "modelRoute"],
    ["model_context_max", "modelContextMax"],
    ["activeModelId", "modelId"],
    ["activeModelRoute", "modelRoute"],
    ["panel_state", "panelState"],
  ] as const) {
    changed = moveKey(value, from, to) || changed;
  }

  const workspaceRoot = typeof value.workspaceRoot === "string" ? value.workspaceRoot.trim() : "";
  if (workspaceRoot && typeof value.projectId !== "string") {
    value.projectId = stableProjectId(workspaceRoot);
    changed = true;
  }

  const activeModel = value.activeModel;
  if (typeof value.modelId !== "string" && activeModel && typeof activeModel === "object" && !Array.isArray(activeModel)) {
    const binding = activeModel as Record<string, unknown>;
    if (typeof binding.modelId === "string") {
      value.modelId = binding.modelId;
      changed = true;
    } else if (typeof binding.id === "string") {
      value.modelId = binding.id;
      changed = true;
    }
    if (typeof value.modelRoute !== "string" && typeof binding.route === "string") {
      value.modelRoute = binding.route;
      changed = true;
    }
  }
  if (typeof value.modelId !== "string" && typeof value.modelBinding === "object" && value.modelBinding) {
    const binding = value.modelBinding as Record<string, unknown>;
    if (typeof binding.modelId === "string") {
      value.modelId = binding.modelId;
      changed = true;
    }
    if (typeof value.modelRoute !== "string" && typeof binding.route === "string") {
      value.modelRoute = binding.route;
      changed = true;
    }
  }

  if (value.panelState === undefined && value.panels !== undefined) {
    value.panelState = value.panels;
    changed = true;
  }
  if (value.panels !== undefined) {
    delete value.panels;
    changed = true;
  }
  // panel_state is renamed above, so run the retirement again after all
  // legacy envelopes have converged on panelState.
  changed = migrateRetiredViewportPanel(value) || changed;

  // These were renderer/runtime snapshots, not durable conversation state.
  // Keeping them makes a restarted session look active and can block a new
  // request indefinitely, so migration drops them rather than guessing.
  for (const key of [
    "activeRequestId",
    "activeAssistantMessageId",
    "active_session_id",
    "active_request_id",
    "isStreaming",
    "activeRun",
    "active_run",
  ]) {
    if (key in value) {
      delete value[key];
      changed = true;
    }
  }

  if (value.schemaVersion !== SESSION_SCHEMA_VERSION || value.schema_version !== undefined) {
    value.schemaVersion = SESSION_SCHEMA_VERSION;
    delete value.schema_version;
    changed = true;
  }
  return { value, changed };
}
