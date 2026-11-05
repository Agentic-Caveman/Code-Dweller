import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";

describe("permission mode ownership UI", () => {
  test("Settings owns one default-for-new-sessions control instead of live session toggles", () => {
    const source = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");

    expect(source).toContain("Default permission mode for new sessions");
    expect(source).not.toContain("function AutonomousModeRows()");
  });

  test("session permissions chip exposes temporary session standing grants", () => {
    const source = readFileSync(new URL("../src/components/chat/PermissionsChip.tsx", import.meta.url), "utf8");

    expect(source).toContain("sessionStanding");
    expect(source).toContain("revokeSessionStanding");
    expect(source).toContain("Session grants");
  });
});
