import { describe, expect, test } from "bun:test";
import {
  displayNormalizationForMonitor,
  relativeZoomForLegacyAbsolute,
  relativeZoomForPreviousBaseline,
} from "./displayScale";

describe("display normalization", () => {
  test("uses 1440 logical pixels as the neutral design height", () => {
    expect(displayNormalizationForMonitor(1440, 1)).toBe(1);
    expect(displayNormalizationForMonitor(2160, 1)).toBe(1.5);
    expect(displayNormalizationForMonitor(1080, 1)).toBe(0.75);
  });

  test("accounts for operating-system display scaling", () => {
    expect(displayNormalizationForMonitor(2160, 1.5)).toBe(1);
    expect(displayNormalizationForMonitor(2880, 2)).toBe(1);
    expect(displayNormalizationForMonitor(2160, 1)).toBe(1.5);
  });

  test("migrates old absolute zoom without changing the visible size", () => {
    const display = displayNormalizationForMonitor(1440, 1);
    const preference = relativeZoomForLegacyAbsolute(0.7, display);
    expect(preference).toBe(0.7);
    expect(preference * display).toBeCloseTo(0.7, 4);
  });

  test("preserves old saved preferences across the baseline change", () => {
    // A previous 150% preference on 1440p was 100% effective; it is now 100%.
    const migrated = relativeZoomForPreviousBaseline(1.5);
    expect(migrated).toBe(1);
    expect(migrated * displayNormalizationForMonitor(1440, 1)).toBe(1);
    // On 4K the old 150% preference was also 150% effective.
    expect(migrated * displayNormalizationForMonitor(2160, 1)).toBe(1.5);
    // Old 100% is preserved as 66.67%, rather than silently enlarged on upgrade.
    const oldDefault = relativeZoomForPreviousBaseline(1);
    expect(oldDefault).toBeCloseTo(2 / 3, 4);
    expect(oldDefault * displayNormalizationForMonitor(1440, 1)).toBeCloseTo(2 / 3, 4);
  });

  test("migrated preferences fit inside the new allowed range", () => {
    expect(relativeZoomForPreviousBaseline(0.5)).toBeCloseTo(1 / 3);
    expect(relativeZoomForPreviousBaseline(2)).toBeCloseTo(4 / 3);
  });
});

