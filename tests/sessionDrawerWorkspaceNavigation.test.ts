import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";

const appSource = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");

describe("left-rail session drawer workspace semantics", () => {
  test("New chat resets the workspace around the newly created session", () => {
    expect(appSource).toContain("await createSessionInCleanWorkstation(workspaceRootForNewSession(undefined));");
  });

  test("selecting a saved session resets the workspace around that session", () => {
    expect(appSource).toContain("await openSessionInCleanWorkstation(sessionId);");
  });

  test("Open in Workspace remains the additive saved-session action", () => {
    expect(appSource).toContain("await openSessionInWorkstation(sessionId);");
  });
});
