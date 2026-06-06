import { describe, expect, test } from "bun:test";
import { advancedSettingSections, localMccLayoutSections } from "../src/components/modelControlSettings";

describe("local MCC settings layout contract", () => {
  test("includes a real context slider and omits runtime benchmark", () => {
    expect(localMccLayoutSections).toContain("context-window");
    expect(localMccLayoutSections).toContain("advanced-settings");
    expect(localMccLayoutSections).not.toContain("runtime-benchmark");
  });

  test("advanced settings expose launch profile keys, not decorative controls", () => {
    const keys = advancedSettingSections.flatMap((section) => section.settings.map((setting) => setting.profileKey));

    expect(keys).toEqual([
      "parallel",
      "specType",
      "specDraftNMax",
      "batchSize",
      "ubatchSize",
      "threads",
      "seed",
      "embeddingMode",
      "mmap",
      "mlock",
    ]);
  });
});
