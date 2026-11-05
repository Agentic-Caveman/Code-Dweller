import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

function appSource(): string {
  return readFileSync(resolve(import.meta.dir, "..", "App.tsx"), "utf8");
}

describe("new-session recent-session navigation", () => {
  test("recent cards use app-level routing and View all opens the sessions drawer", () => {
    const app = appSource();
    const start = app.indexOf("function NewSessionEmptyState(");
    const end = app.indexOf("function RecentSessionChip(", start);
    expect(start).toBeGreaterThanOrEqual(0);
    expect(end).toBeGreaterThan(start);

    const emptyState = app.slice(start, end);
    expect(emptyState).toContain("const loadSessionById = openSessionInFocusedSurface;");
    expect(emptyState).not.toContain("state.loadSessionById");
    expect(emptyState).toContain('const setOpenDrawer = useSessionUiStore((state) => state.setOpenDrawer);');
    expect(emptyState).toContain('onClick={() => setOpenDrawer("chat")}');
  });
});
