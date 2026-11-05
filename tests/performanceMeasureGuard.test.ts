import { describe, expect, test, vi } from "vitest";
import { installPerformanceMeasureCloneGuard } from "../src/diagnostics/performanceMeasureGuard";

describe("performance measure clone guard", () => {
  test("removes React's devtools detail before measuring", () => {
    const measure = vi.fn(() => ({} as PerformanceMeasure)) as unknown as Performance["measure"];
    const target = { measure };

    installPerformanceMeasureCloneGuard(target);
    target.measure("ChatTimelineBubble", {
      start: 1,
      end: 2,
      detail: { devtools: { properties: [["parts", "x".repeat(268_322)]] } },
    });

    expect(measure).toHaveBeenCalledOnce();
    expect(measure).toHaveBeenCalledWith("ChatTimelineBubble", { start: 1, end: 2 });
  });
});
