import { describe, expect, test } from "vitest";
import { readFileSync } from "node:fs";
import {
  DEFAULT_THEME_PRESET,
  MIN_MUTED_CONTRAST,
  floorContrast,
  THEME_PRESETS,
  THEME_TOKEN_NAMES,
  deriveThemeTokens,
  isThemePresetId,
  loadThemePreset,
} from "./themePresets";

describe("theme presets", () => {
  test("every offered preset actually derives a usable palette", async () => {
    for (const preset of THEME_PRESETS) {
      if (!preset.load) continue;
      const tokens = await loadThemePreset(preset.id);
      expect(tokens, `${preset.id} loaded`).toBeTruthy();

      // A theme that half-applies looks broken. These four carry the shell.
      for (const required of ["--bg-base", "--text-primary", "--text-secondary", "--text-muted"] as const) {
        expect(tokens?.[required], `${preset.id} ${required}`).toMatch(/^#[0-9a-fA-F]{3,8}$/);
      }
      // Nothing outside the declared set may be written, or clearing a theme
      // would leave orphaned properties stuck on :root.
      for (const name of Object.keys(tokens ?? {})) {
        expect(THEME_TOKEN_NAMES, `${preset.id} writes only declared tokens`).toContain(name);
      }
    }
  });

  test("the app's own palette is an absence of overrides, not a copy", async () => {
    // Returning null is what lets the runtime clear the properties and fall
    // through to :root. A duplicated palette here would drift from App.css.
    expect(await loadThemePreset(DEFAULT_THEME_PRESET)).toBeNull();
    expect(THEME_PRESETS.find((p) => p.id === DEFAULT_THEME_PRESET)?.load).toBeNull();
  });

  test("ayu dark maps its own colours through", async () => {
    const tokens = await loadThemePreset("ayu-dark");
    expect(tokens?.["--bg-base"]).toBe("#10141c");
    expect(tokens?.["--text-primary"]).toBe("#bfbdb6");
    // Secondary is interpolated: the theme has no third grey to offer.
    expect(tokens?.["--text-secondary"]).toMatch(/^#[0-9a-f]{6}$/);
    expect(tokens?.["--text-secondary"]).not.toBe(tokens?.["--text-primary"]);
    expect(tokens?.["--text-secondary"]).not.toBe(tokens?.["--text-muted"]);
  });

  test("no theme is allowed to put its faintest tier below the readability floor", async () => {
    const luminance = (hex: string) => {
      const c = [1, 3, 5].map((i) => Number.parseInt(hex.slice(i, i + 2), 16));
      const f = (v: number) => (v / 255 <= 0.03928 ? v / 255 / 12.92 : Math.pow((v / 255 + 0.055) / 1.055, 2.4));
      return 0.2126 * f(c[0]) + 0.7152 * f(c[1]) + 0.0722 * f(c[2]);
    };
    const ratio = (a: string, b: string) => {
      const [hi, lo] = [luminance(a), luminance(b)].sort((x, y) => y - x);
      return (hi + 0.05) / (lo + 0.05);
    };

    for (const preset of THEME_PRESETS) {
      if (!preset.load) continue;
      const tokens = await loadThemePreset(preset.id);
      const bg = tokens?.["--bg-base"];
      const muted = tokens?.["--text-muted"];
      const primary = tokens?.["--text-primary"];
      const secondary = tokens?.["--text-secondary"];
      if (!bg || !muted || !primary || !secondary) continue;
      // Editor themes routinely go dimmer than is comfortable outside an
      // editor; ayu-dark's own value lands at 3.07:1.
      // No tolerance: the floor measures the rounded hex it returns, so the
      // returned value genuinely clears the line rather than nearly clearing it.
      expect(ratio(muted, bg), `${preset.id} muted contrast`).toBeGreaterThanOrEqual(MIN_MUTED_CONTRAST);

      // The ramp must descend. Trusting one colour key produced an inverted
      // one for night-owl, whose editorLineNumber.activeForeground (#C5E4FD)
      // is brighter than its foreground — the faintest tier came out as the
      // most prominent thing on screen. Nord came out nearly flat for the
      // related reason that its descriptionForeground is the foreground at 90%
      // alpha. Neither shows up in a floor check; both are obvious here.
      expect(ratio(primary, bg), `${preset.id} primary over secondary`).toBeGreaterThan(ratio(secondary, bg));
      expect(ratio(secondary, bg), `${preset.id} secondary over muted`).toBeGreaterThan(ratio(muted, bg));
    }
  });

  test("flooring composites alpha before measuring, and leaves readable colours alone", () => {
    // Already readable: returned untouched rather than lifted for no reason.
    expect(floorContrast("#ffffff", "#000000")).toBe("#ffffff");
    // A translucent grey renders dimmer than its own hex implies. Measuring the
    // raw value would miss exactly the case the floor exists for.
    const lifted = floorContrast("#5a637840", "#10141c");
    expect(lifted).not.toBe("#5a6378");
    expect(lifted).toMatch(/^#[0-9a-f]{6}$/);
    // Light backgrounds move the other way instead of blindly lightening.
    const onLight = floorContrast("#cccccc", "#ffffff");
    expect(Number.parseInt(onLight.slice(1, 3), 16)).toBeLessThan(0xcc);
  });

  test("a theme missing a key yields no token rather than a broken one", () => {
    const sparse = deriveThemeTokens({ colors: { "editor.background": "#000000" } });
    expect(sparse["--bg-base"]).toBe("#000000");
    expect(sparse["--text-primary"]).toBeUndefined();
    expect(sparse["--text-secondary"]).toBeUndefined();
    expect(deriveThemeTokens({})).toEqual({});
  });

  test("preset ids agree with the Rust allowlist", () => {
    // Four layers have to agree for a setting to work end to end; the density
    // control spent the whole Electron migration looking broken because they
    // did not. Rust silently normalizes an unknown value back to the default,
    // so a preset missing there is a picker entry that never persists.
    const rust = readFileSync("src-tauri/src/boot.rs", "utf8");
    const block = rust.slice(rust.indexOf("const COLOR_THEMES"), rust.indexOf("];", rust.indexOf("const COLOR_THEMES")));
    for (const preset of THEME_PRESETS) {
      expect(block, `${preset.id} present in COLOR_THEMES`).toContain(`"${preset.id}"`);
    }
    expect(block).toContain(`"${DEFAULT_THEME_PRESET}"`);
  });

  test("unknown ids are rejected before they reach preferences", () => {
    expect(isThemePresetId("ayu-dark")).toBe(true);
    expect(isThemePresetId("dracula")).toBe(false);
    expect(isThemePresetId("")).toBe(false);
  });
});
