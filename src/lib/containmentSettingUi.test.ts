import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

describe("Containment settings entry point", () => {
  test("Settings exposes Containment as its own section", () => {
    const app = readFileSync(resolve(import.meta.dir, "..", "App.tsx"), "utf8");
    expect(app).toContain('  | "containment"');
    expect(app).toContain('{ id: "containment", label: "Containment", icon: Lock }');
    expect(app).toContain('{activeSection === "containment" && <ContainmentSettingsCard />}');
  });
});
