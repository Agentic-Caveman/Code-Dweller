import { describe, expect, mock, test } from "bun:test";
import { readFileSync } from "node:fs";

type InvokeCall = { command: string; args?: Record<string, unknown> };
const invokeCalls: InvokeCall[] = [];

mock.module("@tauri-apps/api/core", () => ({
  invoke: async (command: string, args?: Record<string, unknown>) => {
    invokeCalls.push({ command, args });
    return { success: true, degraded: false, reason: null, decision: "revoke" };
  },
}));

import { PERMISSION_COMMANDS, permissionRevokeStanding } from "../src/ipc/permissions";

describe("standing permission display", () => {
  test("settings renders backend display metadata instead of the raw grant key", () => {
    const source = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");

    expect(source).toContain("perm.display.label");
    expect(source).toContain("perm.display.command");
    expect(source).toContain("perm.display.cwd");
    expect(source).not.toContain("title={actionType}>{actionType}</span>");
    expect(source).not.toContain("{perm.scope}</span>");
  });

  test("revoke sends the exact original raw grant key", async () => {
    invokeCalls.length = 0;
    const raw = String.raw`protected:external_irreversible|cwd:e:\repo|cmd:git push`;

    await permissionRevokeStanding(raw);

    expect(invokeCalls).toEqual([
      {
        command: PERMISSION_COMMANDS.revokeStanding,
        args: { actionType: raw },
      },
    ]);
  });
});
