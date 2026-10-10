import { describe, expect, test } from "vitest";
import { sameWorkspacePath, workspacePathIdentity } from "./workspacePathIdentity";

describe("workspacePathIdentity", () => {
  test("treats ordinary and Windows verbatim drive paths as the same workspace", () => {
    expect(sameWorkspacePath("E:\\code_dweller_tauri_dev", "\\\\?\\E:\\code_dweller_tauri_dev")).toBe(true);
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
