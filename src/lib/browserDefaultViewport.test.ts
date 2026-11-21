import { describe, expect, test } from "vitest";
import { prospectiveBrowserViewport } from "./browserDefaultViewport";
import { defaultWorkspaceLayout, openWorkspaceSurface } from "../stores/workspaceLayoutStore";

describe("default background viewport", () => {
  test("matches the first Browser tile's half-workstation size, not 1280x800", () => {
    const size = prospectiveBrowserViewport(1920, 1080, 1, defaultWorkspaceLayout());
    expect(size).toEqual({ width: 926, height: 964 });
  });

  test("recomputes for other screen sizes, DPI, and existing workspace panels", () => {
    const original = prospectiveBrowserViewport(2560, 1440, 1, defaultWorkspaceLayout());
    const scaled = prospectiveBrowserViewport(2560, 1440, 1.5, defaultWorkspaceLayout());
    expect(scaled.width).toBe(Math.round(original.width * 1.5));
    const layout = openWorkspaceSurface(defaultWorkspaceLayout(), { id: "another", kind: "diff", title: "Diff" });
    const next = prospectiveBrowserViewport(2560, 1440, 1, layout);
    expect(next.width).toBeGreaterThanOrEqual(original.width);
    expect(next.height).toBeLessThan(original.height);
  });

  test("bounds unsafe tiny or enormous viewports", () => {
    expect(prospectiveBrowserViewport(80, 80, 1, defaultWorkspaceLayout()))
      .toEqual({ width: 320, height: 240 });
    expect(prospectiveBrowserViewport(9000, 6000, 2, defaultWorkspaceLayout()))
      .toEqual({ width: 3840, height: 2160 });
  });
});
