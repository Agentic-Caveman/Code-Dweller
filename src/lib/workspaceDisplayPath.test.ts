import { describe, expect, test } from "bun:test";
import { hasDistinctPhysicalPath, logicalWorkspacePath } from "./workspaceDisplayPath";

describe("logicalWorkspacePath", () => {
  test("reduces a worker checkout path to the project-relative file", () => {
    expect(
      logicalWorkspacePath(
        "\\\\?\\C:\\Users\\alice\\.codedweller\\worker-roots\\p-89e02d77f0258a5f\\sess-1790084427586604200\\checkout\\F10_test\\fm02.txt",
      ),
    ).toBe("F10_test/fm02.txt");
  });

  test("handles a forward-slash checkout path", () => {
    expect(
      logicalWorkspacePath("/home/me/.codedweller/worker-roots/p-1/sess-2/checkout/src/app.ts"),
    ).toBe("src/app.ts");
  });

  test("leaves an ordinary project path alone apart from separators", () => {
    expect(logicalWorkspacePath("E:\\code_dweller_tauri_dev\\src\\App.tsx")).toBe(
      "E:/code_dweller_tauri_dev/src/App.tsx",
    );
    expect(logicalWorkspacePath("src/App.tsx")).toBe("src/App.tsx");
  });

  test("strips the Windows extended-length prefix", () => {
    expect(logicalWorkspacePath("\\\\?\\E:\\repo\\src\\App.tsx")).toBe("E:/repo/src/App.tsx");
  });

  test("reports whether provenance adds anything the reader cannot see", () => {
    expect(
      hasDistinctPhysicalPath("/root/.codedweller/worker-roots/p-1/sess-2/checkout/src/app.ts"),
    ).toBe(true);
    expect(hasDistinctPhysicalPath("src/app.ts")).toBe(false);
  });

  test("a file literally named checkout is not mistaken for the marker", () => {
    expect(logicalWorkspacePath("src/checkout.ts")).toBe("src/checkout.ts");
  });
});
