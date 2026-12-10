import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";

describe("permission mode ownership UI", () => {

  test("session permissions chip exposes temporary session standing grants", () => {
    const source = readFileSync(new URL("../src/components/chat/PermissionsChip.tsx", import.meta.url), "utf8");

    expect(source).toContain("sessionStanding");
    expect(source).toContain("revokeSessionStanding");
    expect(source).toContain("Session grants");
  });
});
