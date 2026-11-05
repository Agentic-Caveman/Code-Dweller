import { describe, expect, test } from "bun:test";
import { migrateSessionRecord, SESSION_SCHEMA_VERSION } from "./sessionMigration";

describe("session persistence migration", () => {
  test("adds stable project identity and preserves old chat data", () => {
    const legacy = {
      sessionId: "session-a",
      workspaceRoot: "C:/repo",
      messages: [{ id: "m1", role: "user", content: "keep me" }],
      activeModelId: "local.gguf",
      activeModelRoute: "local",
      activeRequestId: "stale-request",
      isStreaming: true,
    };
    const migrated = migrateSessionRecord(legacy);
    expect(migrated.changed).toBe(true);
    expect(migrated.value.schemaVersion).toBe(SESSION_SCHEMA_VERSION);
    expect(migrated.value.projectId).toMatch(/^project-/);
    expect(migrated.value.modelId).toBe("local.gguf");
    expect(migrated.value.modelRoute).toBe("local");
    expect(migrated.value.activeRequestId).toBeUndefined();
    expect(migrated.value.isStreaming).toBeUndefined();
    expect(migrated.value.messages).toEqual(legacy.messages);
  });

  test("retires the old viewport identity and is byte-stable on a second migration", () => {
    const legacy = {
      sessionId: "session-panels",
      panels: { viewport: { mode: "docked" } },
      panelState: { viewport: { mode: "detached" } },
    };
    const first = migrateSessionRecord(legacy).value;
    expect(first.panelState).toEqual({ files: { mode: "detached" } });
    expect(first.panels).toBeUndefined();
    const second = migrateSessionRecord(first);
    expect(second.changed).toBe(false);
    expect(second.value).toEqual(first);
  });

  test("current-schema panel envelopes migrate viewport to Code without a schema bump", () => {
    const migrated = migrateSessionRecord({
      sessionId: "session-current-panels",
      schemaVersion: SESSION_SCHEMA_VERSION,
      permissionMode: "ask",
      panelState: {
        panels: {
          viewport: { mode: "docked" },
          agents: { mode: "docked" },
        },
        dockOrder: ["agents", "viewport", "files"],
        planDagOpen: false,
      },
    });
    expect(migrated.changed).toBe(true);
    expect(migrated.value.panelState).toEqual({
      panels: {
        files: { mode: "docked" },
        agents: { mode: "docked" },
      },
      dockOrder: ["agents", "files"],
      planDagOpen: false,
    });
  });

  test("snake_case legacy panel_state also retires viewport", () => {
    const migrated = migrateSessionRecord({
      session_id: "session-snake-panels",
      schema_version: 1,
      panel_state: {
        panels: { viewport: { mode: "docked" } },
        dockOrder: ["viewport"],
        planDagOpen: false,
      },
    });
    expect(migrated.value.panelState).toEqual({
      panels: { files: { mode: "docked" } },
      dockOrder: ["files"],
      planDagOpen: false,
    });
  });

  test("missing or invalid permission mode migrates conservatively to ask", () => {
    for (const value of [
      { sessionId: "legacy-missing", schemaVersion: 1 },
      { sessionId: "legacy-invalid", schemaVersion: 1, permissionMode: "whatever" },
    ]) {
      const migrated = migrateSessionRecord(value);
      expect(migrated.value.permissionMode).toBe("ask");
      expect(migrated.changed).toBe(true);
    }
  });

  test("valid existing permission mode survives migration", () => {
    const migrated = migrateSessionRecord({ sessionId: "existing-fafo", schemaVersion: 1, permissionMode: "fafo" });
    expect(migrated.value.permissionMode).toBe("fafo");
  });

  test("rejects a future schema without silently rewriting it", () => {
    expect(() => migrateSessionRecord({ sessionId: "future", schemaVersion: SESSION_SCHEMA_VERSION + 1 })).toThrow(/newer/);
  });

  test("never authors or rewrites the backend-owned workspace records", () => {
    const legacy = migrateSessionRecord({ sessionId: "legacy-rooted", schemaVersion: 2, workspaceRoot: "C:/repo" });
    expect(legacy.value.workspacePolicy).toBeUndefined();
    expect(legacy.value.workspaceAssignment).toBeUndefined();

    const backendOwned = {
      sessionId: "backend-owned",
      schemaVersion: 1,
      workspacePolicy: { schema: 1, isolateMainAgent: false, isolateMutatingSubagents: true, revision: 3, bound: true, provenance: "migrated_compatibility" },
      workspaceAssignment: { schema: 99, ownerSessionId: "backend-owned" },
    };
    const migrated = migrateSessionRecord(backendOwned);
    expect(migrated.value.workspacePolicy).toEqual(backendOwned.workspacePolicy);
    expect(migrated.value.workspaceAssignment).toEqual(backendOwned.workspaceAssignment);
  });
});
