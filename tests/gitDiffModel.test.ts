import { describe, expect, test } from "bun:test";
import { gitDiffScopeForSelection, parseGitDiffLines } from "../src/lib/gitDiffModel";

describe("gitDiffScopeForSelection", () => {
  test("maps no Project Root selection to the full working tree", () => {
    expect(gitDiffScopeForSelection(null)).toEqual({ kind: "all" });
  });

  test("maps a file selection to a file diff scope", () => {
    expect(gitDiffScopeForSelection({ kind: "file", path: "src/App.tsx" })).toEqual({
      kind: "file",
      path: "src/App.tsx",
    });
  });

  test("maps a folder selection to a combined folder diff scope", () => {
    expect(gitDiffScopeForSelection({ kind: "folder", path: "src/components" })).toEqual({
      kind: "folder",
      path: "src/components",
    });
  });
});

describe("parseGitDiffLines", () => {
  test("classifies git metadata, hunks, added, removed, and context lines", () => {
    const lines = parseGitDiffLines(
      [
        "diff --git a/src/App.tsx b/src/App.tsx",
        "index 1111111..2222222 100644",
        "--- a/src/App.tsx",
        "+++ b/src/App.tsx",
        "@@ -1,3 +1,4 @@",
        " import React from \"react\";",
        "-const oldName = true;",
        "+const newName = true;",
        " export default App;",
      ].join("\n"),
    );

    expect(lines.map((line) => line.type)).toEqual([
      "meta",
      "meta",
      "meta",
      "meta",
      "hunk",
      "ctx",
      "rem",
      "add",
      "ctx",
    ]);
  });

  test("returns no renderable lines for an empty diff body", () => {
    expect(parseGitDiffLines("\n\n")).toEqual([]);
  });
});
