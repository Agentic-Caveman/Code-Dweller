import { describe, expect, it } from "vitest";
import { workspaceRootForNewSession } from "./sessionWorkspaceRoot";

describe("workspaceRootForNewSession", () => {
  // Root selection and the explicit Just Chatting choice are separate state.
  // A new session starts with no project root; the composer cannot start a Main
  // turn until the user chooses a project or Just Chatting. This helper must
  // therefore never copy the previous session's project into the new one.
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
