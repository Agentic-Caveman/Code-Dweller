import { describe, expect, test } from "bun:test";
import {
  displayNormalizationForMonitor,
  relativeZoomForLegacyAbsolute,
} from "./displayScale";

describe("display normalization", () => {
  test("uses 2160 logical pixels as the neutral design height", () => {
    expect(displayNormalizationForMonitor(2160, 1)).toBe(1);
    expect(displayNormalizationForMonitor(1440, 1)).toBeCloseTo(2 / 3, 4);
    expect(displayNormalizationForMonitor(1080, 1)).toBe(0.5);
  });

  test("accounts for operating-system display scaling", () => {
    expect(displayNormalizationForMonitor(2160, 1.5)).toBeCloseTo(2 / 3, 4);
    expect(displayNormalizationForMonitor(2880, 2)).toBeCloseTo(2 / 3, 4);
  });

  test("migrates old absolute zoom without changing the visible size", () => {
    const display = displayNormalizationForMonitor(1440, 1);
    const preference = relativeZoomForLegacyAbsolute(0.7, display);
    expect(preference).toBeCloseTo(1.05, 2);
    expect(preference * display).toBeCloseTo(0.7, 4);
  });
});

