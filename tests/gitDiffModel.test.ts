import { describe, expect, test } from "bun:test";
import { gitDiffScopeForSelection, parseGitDiffFiles, parseGitDiffLines } from "../src/lib/gitDiffModel";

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

describe("parseGitDiffFiles", () => {
  test("header-shaped source lines remain edits and retain the actual file identity", () => {
    const diff = ["--- a/calendar.html", "+++ b/calendar.html", "@@ -80,2 +80,1 @@", "--- old note", "-second note", "+++ new note"].join("\n");
    expect(parseGitDiffLines(diff).map((line) => line.type)).toEqual(["meta", "meta", "hunk", "rem", "rem", "add"]);
    expect(parseGitDiffFiles(diff)[0]).toMatchObject({ path: "calendar.html", added: 1, removed: 2 });
    expect(parseGitDiffFiles(["@@ -1,1 +1,1 @@", "--- old", "+++ new"].join("\n"))[0]).toMatchObject({ oldPath: null, newPath: null, added: 1, removed: 1 });
  });
  test("models multiple files with independent counts and hidden metadata", () => {
    const files = parseGitDiffFiles([
      'diff --git "a/src/old name.ts" "b/src/new name.ts"',
      "similarity index 91%",
      "rename from src/old name.ts",
      "rename to src/new name.ts",
      '--- "a/src/old name.ts"',
      '+++ "b/src/new name.ts"',
      "@@ -1,2 +1,2 @@",
      "-old",
      "+new",
      " same",
      "diff --git a/src/new.ts b/src/new.ts",
      "new file mode 100644",
      "--- /dev/null",
      "+++ b/src/new.ts",
      "@@ -0,0 +1,2 @@",
      "+one",
      "+two",
    ].join("\n"));

    expect(files).toHaveLength(2);
    expect(files[0]).toMatchObject({
      path: "src/new name.ts",
      oldPath: "src/old name.ts",
      newPath: "src/new name.ts",
      status: "renamed",
      added: 1,
      removed: 1,
    });
    expect(files[0].metadata.every((line) => line.type === "meta")).toBe(true);
    expect(files[0].hunks.some((line) => line.type === "meta")).toBe(false);
    expect(files[1]).toMatchObject({ path: "src/new.ts", oldPath: null, status: "added", added: 2, removed: 0 });
  });

  test("preserves deleted, binary, and mode-only sections without fabricating hunks", () => {
    const files = parseGitDiffFiles([
      "diff --git a/gone.txt b/gone.txt",
      "deleted file mode 100644",
      "--- a/gone.txt",
      "+++ /dev/null",
      "@@ -1 +0,0 @@",
      "-gone",
      "diff --git a/image.png b/image.png",
      "Binary files a/image.png and b/image.png differ",
      "diff --git a/run.sh b/run.sh",
      "old mode 100644",
      "new mode 100755",
    ].join("\n"));

    expect(files.map((file) => file.status)).toEqual(["deleted", "binary", "mode"]);
    expect(files[0]).toMatchObject({ path: "gone.txt", newPath: null, removed: 1 });
    expect(files[1].hunks).toEqual([]);
    expect(files[2].hunks).toEqual([]);
  });
});
