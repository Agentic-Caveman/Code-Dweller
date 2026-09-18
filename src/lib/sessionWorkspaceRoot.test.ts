import { describe, expect, it } from "vitest";
import { workspaceRootForNewSession } from "./sessionWorkspaceRoot";

describe("workspaceRootForNewSession", () => {
  // The rule: a new session starts with the picker showing "select root", and
  // the workspace is the app's own source root until a folder is chosen. This
  // used to copy whatever root was active at that instant, so a new session
  // silently adopted the previous session's project.
  it("starts a new session with no root", () => {
    expect(workspaceRootForNewSession(undefined)).toBeNull();
  });

  it("keeps an explicit unscoped request unscoped", () => {
    expect(workspaceRootForNewSession(null)).toBeNull();
  });

  it("honours an explicitly requested project", () => {
    expect(workspaceRootForNewSession("E:\\other")).toBe("E:\\other");
  });

  it("treats a blank request as no root", () => {
    expect(workspaceRootForNewSession("   ")).toBeNull();
  });
});
