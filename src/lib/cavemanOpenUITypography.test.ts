import { describe, expect, it } from "vitest";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { cavemanOpenUITypography as theme } from "./cavemanOpenUITypography";

describe("OpenUI typography integration", () => {
  it("uses Geist and Geist Mono for every compound font instead of vendor faces", () => {
    expect(theme.fontBody).toContain("Geist");
    expect(theme.fontHeading).toBe(theme.fontBody);
    expect(theme.fontLabel).toBe(theme.fontBody);
    expect(theme.fontNumbers).toBe(theme.fontBody);
    expect(theme.fontCode).toContain("Geist Mono");
    for (const [key, value] of Object.entries(theme)) {
      if (!/^text(?:Body|Heading|Label|Numbers|Code)/.test(key)) continue;
      expect(value, key).toContain("Geist");
      expect(value, key).toContain("var(--ui-scale, 1)");
      expect(value, key).not.toMatch(/Inter|SFMono/);
    }
  });

  it("keeps the selected OpenUI sizes, weight hierarchy, and density behavior", () => {
    expect(theme.textBodyDefault).toContain("400 calc(16px * var(--ui-scale, 1))/1.5");
    expect(theme.textBodySm).toContain("400 calc(14px * var(--ui-scale, 1))/1.5");
    expect(theme.textBodyXs).toContain("400 calc(12px * var(--ui-scale, 1))/1.5");
    expect(theme.textHeadingXs).toContain("600 calc(16px * var(--ui-scale, 1))/1.25");
    expect(theme.textHeadingXl).toContain("700 calc(32px * var(--ui-scale, 1))/1.1");
    expect(theme.textCodeDefault).toContain("Geist Mono");
    expect(theme.fontSizeMd).toContain("var(--ui-scale, 1)");
  });

  it("covers every installed vendor compound font and font-size token", () => {
    const vendor = readFileSync(resolve(
      "node_modules/@openuidev/react-ui/dist/layered/styles/openui-defaults.css",
    ), "utf8");
    const tokens = [...vendor.matchAll(/--openui-((?:text-(?:body|heading|label|numbers|code)|font-size|font-(?:body|heading|label|numbers|code))-[\w-]+):/g)]
      .map((match) => match[1])
      .filter((token) => !token.endsWith("-letter-spacing"));
    expect(tokens.length).toBeGreaterThan(40);
    for (const token of new Set(tokens)) {
      const key = token.replace(/-([a-z0-9])/g, (_, character: string) => character.toUpperCase());
      expect(Object.hasOwn(theme, key), `OpenUI token ${token} lacks an override`).toBe(true);
    }
  });
});
