import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";

const css = readFileSync(new URL("../src/App.css", import.meta.url), "utf8");

describe("native checkbox appearance", () => {
  test("uses the current mode accent and dark rendering for native checkboxes", () => {
    expect(css).toMatch(/input\[type="checkbox"\]\s*\{\s*color-scheme:\s*dark;\s*accent-color:\s*var\(--mode-accent\);\s*\}/);
  });

  test("keeps native checkbox sizing overridable and honors light theme", () => {
    expect(css).toMatch(/:where\(input\[type="checkbox"\]\)\s*\{\s*width:\s*1rem;\s*height:\s*1rem;/);
    expect(css).toMatch(/:root\[data-theme="light"\]\s+input\[type="checkbox"\]\s*\{\s*color-scheme:\s*light;/);
    // Do not replace native inputs with decorative controls: disabled, keyboard,
    // and high-contrast behavior must remain browser-authoritative.
    expect(css).not.toMatch(/input\[type="checkbox"\]\s*\{[^}]*appearance:\s*none/s);
  });
});
