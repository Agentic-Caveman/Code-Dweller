import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

describe("Sessions drawer load-path regression", () => {
  test("renders cached sessions immediately and does not wait on projects or trash", () => {
    const app = readFileSync(resolve(import.meta.dir, "..", "App.tsx"), "utf8");
    const start = app.indexOf("function ChatSessionsDrawer(");
    const end = app.indexOf("const attentionSeedKey", start);
    expect(start).toBeGreaterThanOrEqual(0);
    expect(end).toBeGreaterThan(start);
    const drawer = app.slice(start, end);
    expect(drawer).toContain("useState<SessionMetadata[]>(() => cachedSessionCatalog() ?? [])");
    expect(drawer).toContain("void listSessions().then(");
    expect(drawer).toContain("void listProjects().then(");
    expect(drawer).toContain("void getSessionTrashSettings().then(");
    expect(drawer).not.toContain("Promise.all(");
  });

  test("invalidations discard the previous snapshot and every lookup refreshes it", () => {
    const catalog = readFileSync(
      resolve(import.meta.dir, "..", "stores", "sessionCatalog.ts"), "utf8",
    );
    expect(catalog).toContain("export function cachedSessionCatalog()");
    expect(catalog).toContain("lastSessionCatalog = sessions;");
    expect(catalog).toContain("lastSessionCatalog = null;");
  });
});
