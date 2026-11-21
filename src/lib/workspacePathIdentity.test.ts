import { describe, expect, test } from "vitest";
import { copyableWorkspacePath, sameWorkspacePath, workspacePathIdentity } from "./workspacePathIdentity";

describe("workspacePathIdentity", () => {
  test("treats ordinary and Windows verbatim drive paths as the same workspace", () => {
    expect(sameWorkspacePath("E:\\sample_project", "\\\\?\\E:\\sample_project")).toBe(true);
  });

  test("treats ordinary and Windows verbatim UNC paths as the same workspace", () => {
    expect(sameWorkspacePath("\\\\server\\share\\repo", "\\\\?\\UNC\\server\\share\\repo")).toBe(true);
  });

  test("normalizes slash direction, case, and trailing separators", () => {
    expect(workspacePathIdentity("E:\\Repo\\")).toBe(workspacePathIdentity("e:/repo"));
  });

  test("keeps different roots different", () => {
    expect(sameWorkspacePath("E:\\repo-a", "E:\\repo-b")).toBe(false);
  });
});

describe("copyableWorkspacePath", () => {
  test("copies canonicalized Windows drive paths without the Win32 verbatim prefix", () => {
    expect(copyableWorkspacePath("\\\\?\\E:\\flint_standalone\\the_cave\\NEXT-AGENT-HANDOFF-2026-10-25.md"))
      .toBe("E:\\flint_standalone\\the_cave\\NEXT-AGENT-HANDOFF-2026-10-25.md");
  });

  test("converts extended UNC shares back into normal double-backslash paths", () => {
    expect(copyableWorkspacePath("\\\\?\\UNC\\server\\share\\Folder\\File.md"))
      .toBe("\\\\server\\share\\Folder\\File.md");
    expect(copyableWorkspacePath("\\\\?\\unc\\server\\share\\File.md"))
      .toBe("\\\\server\\share\\File.md");
  });

  test("leaves ordinary paths and untranslatable device paths unchanged", () => {
    for (const path of ["E:\\Project\\File.md", "\\\\server\\share\\File.md", "/home/user/File.md", "\\\\?\\Volume{1234}\\File.md"]) {
      expect(copyableWorkspacePath(path)).toBe(path);
    }
  });
});
