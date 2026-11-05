import { describe, expect, test } from "bun:test";
import { buildDiffFileModel } from "./diffBlockModel";
import { splitDiffRows, unifiedDiffRows, type DiffRenderRow } from "./diffRenderRows";
import { joinGitDiffPages, parseGitDiffLines } from "./gitDiffModel";

function rowsFor(patch: string): DiffRenderRow[] {
  return unifiedDiffRows(buildDiffFileModel(parseGitDiffLines(patch)));
}

function body(rows: DiffRenderRow[]): string[] {
  return rows
    .filter((row) => row.kind !== "hunk")
    .map((row) => `${row.kind === "addition" ? "+" : row.kind === "deletion" ? "-" : " "}${row.text}`);
}

describe("unified diff rows", () => {
  // The defect this model exists to make unrepresentable: the previous pairer
  // scanned rows to find where a deletion run ended, walked past it into the
  // additions, and so rendered every addition twice while dropping the run's
  // first deletion — a viewer that silently hid a real deleted line.
  test("renders a replacement's lines exactly once each", () => {
    const rows = rowsFor(
      [
        "@@ -146,4 +147,8 @@ function hydrate()",
        "   const current = codeMode.getState();",
        "-    if (inFlight.get(id) === root) return;",
        "-    if (lastHydrated.get(id) === root && tree) return;",
        "+    if (sameWorkspacePath(current.root, root)) return;",
        "+    if (inFlight.get(id) === identity) return;",
        "+    if (",
        "+      lastHydrated.get(id) === identity",
        "+      && tree",
        "+    ) return;",
        "   } else if (!current.root) {",
      ].join("\n"),
    );

    expect(body(rows)).toEqual([
      "   const current = codeMode.getState();",
      "-    if (inFlight.get(id) === root) return;",
      "-    if (lastHydrated.get(id) === root && tree) return;",
      "+    if (sameWorkspacePath(current.root, root)) return;",
      "+    if (inFlight.get(id) === identity) return;",
      "+    if (",
      "+      lastHydrated.get(id) === identity",
      "+      && tree",
      "+    ) return;",
      "   } else if (!current.root) {",
    ]);
  });

  test("numbers both sides from the hunk header", () => {
    const rows = rowsFor(
      ["@@ -10,3 +20,3 @@", " keep", "-was", "+now", " tail"].join("\n"),
    ).filter((row) => row.kind !== "hunk");

    expect(rows.map((row) => [row.oldNumber, row.newNumber])).toEqual([
      [10, 20],
      [11, null],
      [null, 21],
      [12, 22],
    ]);
  });

  test("pairs each deletion with the addition that replaced it", () => {
    const rows = rowsFor(["@@ -1,2 +1,2 @@", "-alpha one", "-beta two", "+alpha ONE", "+beta TWO"].join("\n"));
    const changed = rows.filter((row) => row.kind === "deletion" || row.kind === "addition");

    expect(changed.map((row) => row.pairText)).toEqual(["alpha ONE", "beta TWO", "alpha one", "beta two"]);
  });

  test("leaves surplus lines of an uneven replacement unpaired", () => {
    const rows = rowsFor(["@@ -1,1 +1,3 @@", "-only", "+first", "+second", "+third"].join("\n"));
    const changed = rows.filter((row) => row.kind === "deletion" || row.kind === "addition");

    expect(changed.map((row) => row.pairText)).toEqual(["first", "only", null, null]);
  });

  test("a pure insertion has no deletions and a pure removal no additions", () => {
    const inserted = rowsFor(["@@ -0,0 +1,2 @@", "+one", "+two"].join("\n"));
    const removed = rowsFor(["@@ -1,2 +0,0 @@", "-one", "-two"].join("\n"));

    expect(inserted.filter((row) => row.kind === "deletion")).toHaveLength(0);
    expect(body(inserted)).toEqual(["+one", "+two"]);
    expect(removed.filter((row) => row.kind === "addition")).toHaveLength(0);
    expect(body(removed)).toEqual(["-one", "-two"]);
  });

  test("keeps every line across several hunks and blocks", () => {
    const rows = rowsFor(
      [
        "@@ -1,4 +1,4 @@",
        " a",
        "-b",
        "+B",
        " c",
        "-d",
        "+D",
        "@@ -20,3 +20,4 @@",
        " x",
        "+y",
        " z",
      ].join("\n"),
    );

    expect(body(rows)).toEqual([" a", "-b", "+B", " c", "-d", "+D", " x", "+y", " z"]);
  });

  test("row counts match what the model predicted", () => {
    const model = buildDiffFileModel(
      parseGitDiffLines(["@@ -1,3 +1,4 @@", " a", "-b", "-c", "+B", "+C", "+D", " e"].join("\n")),
    );
    const rows = unifiedDiffRows(model).filter((row) => row.kind !== "hunk");

    expect(rows).toHaveLength(model.unifiedRowCount);
    expect(model.unifiedRowCount).toBe(7);
    expect(model.splitRowCount).toBe(5);
  });
});

describe("git plumbing stays out of the body", () => {
  // `\ No newline at end of file` matches no +/-/@@ prefix, so the old parser
  // classified it as context: it rendered as a line of the file *and* consumed
  // a line number on both sides, shifting everything after it.
  test("the no-newline marker is a property of a line, not a line", () => {
    const model = buildDiffFileModel(
      parseGitDiffLines(["@@ -0,0 +1 @@", "+hello world", "\\ No newline at end of file"].join("\n")),
    );
    const rows = unifiedDiffRows(model).filter((row) => row.kind !== "hunk");

    expect(body(rows)).toEqual(["+hello world"]);
    expect(rows[0].noEof).toBe(true);
    expect(rows[0].newNumber).toBe(1);
  });

  test("file headers are metadata, never body rows", () => {
    const model = buildDiffFileModel(
      parseGitDiffLines(
        [
          "diff --git a/f.txt b/f.txt",
          "new file mode 100644",
          "index 0000000..3b18e51",
          "--- /dev/null",
          "+++ b/f.txt",
          "@@ -0,0 +1 @@",
          "+hello",
        ].join("\n"),
      ),
    );

    expect(body(unifiedDiffRows(model))).toEqual(["+hello"]);
    expect(model.metadata).toContain("new file mode 100644");
  });

  test("a body with no hunk header still renders, anchored at line 1", () => {
    const rows = rowsFor(["-old", "+new"].join("\n")).filter((row) => row.kind !== "hunk");

    expect(rows.map((row) => [row.oldNumber, row.newNumber])).toEqual([
      [1, null],
      [null, 1],
    ]);
  });
});

describe("hunk separators", () => {
  test("report how much of the file the hunk skipped", () => {
    const rows = rowsFor(["@@ -1,1 +1,1 @@", " a", "@@ -40,1 +40,1 @@ render()", " z"].join("\n"));
    const separators = rows.filter((row) => row.kind === "hunk");

    expect(separators).toHaveLength(1);
    expect(separators[0]).toMatchObject({ hiddenBefore: 38, label: "render()" });
  });

  test("a diff that starts at the top of the file opens without one", () => {
    const rows = rowsFor(["@@ -1,1 +1,1 @@", "-a", "+b"].join("\n"));

    expect(rows.filter((row) => row.kind === "hunk")).toHaveLength(0);
  });
});

describe("split diff rows", () => {
  function splitFor(patch: string) {
    return splitDiffRows(buildDiffFileModel(parseGitDiffLines(patch)));
  }

  test("puts each deletion across from the addition that replaced it", () => {
    const rows = splitFor(["@@ -1,2 +1,2 @@", "-alpha one", "-beta two", "+alpha ONE", "+beta TWO"].join("\n"))
      .filter((row) => row.kind === "pair");

    expect(
      rows.map((row) => (row.kind === "pair" ? [row.left?.text ?? null, row.right?.text ?? null] : null)),
    ).toEqual([
      ["alpha one", "alpha ONE"],
      ["beta two", "beta TWO"],
    ]);
  });

  test("a replacement occupies max(deletions, additions) rows, padding the short side", () => {
    const rows = splitFor(["@@ -1,1 +1,3 @@", "-only", "+first", "+second", "+third"].join("\n"))
      .filter((row) => row.kind === "pair");

    expect(rows).toHaveLength(3);
    expect(
      rows.map((row) => (row.kind === "pair" ? [row.left?.text ?? null, row.right?.text ?? null] : null)),
    ).toEqual([
      ["only", "first"],
      [null, "second"],
      [null, "third"],
    ]);
  });

  test("context appears on both sides with each side's own number", () => {
    const rows = splitFor(["@@ -10,2 +20,2 @@", " keep", "-was", "+now"].join("\n")).filter(
      (row) => row.kind === "pair",
    );
    const first = rows[0];

    expect(first.kind === "pair" && first.left).toMatchObject({ kind: "context", number: 10, text: "keep" });
    expect(first.kind === "pair" && first.right).toMatchObject({ kind: "context", number: 20, text: "keep" });
  });

  test("carries the same source lines as the unified model", () => {
    const patch = [
      "@@ -1,4 +1,4 @@",
      " a",
      "-b",
      "-c",
      "+B",
      "+C",
      "+D",
      " e",
    ].join("\n");
    const model = buildDiffFileModel(parseGitDiffLines(patch));

    const unified = unifiedDiffRows(model)
      .filter((row) => row.kind !== "hunk")
      .map((row) => `${row.kind}:${row.text}`)
      .sort();
    const split = splitDiffRows(model)
      .flatMap((row) => (row.kind === "pair" ? [row.left, row.right] : []))
      .filter((cell) => cell !== null)
      // Context is one line shown on both sides, so it is counted once.
      .filter((cell, index, all) =>
        cell!.kind !== "context" ? true : all.findIndex((other) => other!.kind === "context" && other!.text === cell!.text) === index,
      )
      .map((cell) => `${cell!.kind}:${cell!.text}`)
      .sort();

    expect(split).toEqual(unified);
  });

  test("row counts match what the model predicted", () => {
    const model = buildDiffFileModel(
      parseGitDiffLines(["@@ -1,3 +1,4 @@", " a", "-b", "-c", "+B", "+C", "+D", " e"].join("\n")),
    );

    expect(splitDiffRows(model).filter((row) => row.kind === "pair")).toHaveLength(model.splitRowCount);
  });
});

describe("joining a file's bounded pages", () => {
  test("keeps one file header and every hunk", () => {
    // Each backend page is self-contained: it repeats the preamble and opens
    // its own hunk. Joining must not render the same file twice.
    const first = [
      "diff --git a/src/app.ts b/src/app.ts",
      "--- a/src/app.ts",
      "+++ b/src/app.ts",
      "@@ -1,2 +1,2 @@",
      "-one",
      "+ONE",
    ].join("\n");
    const second = [
      "diff --git a/src/app.ts b/src/app.ts",
      "--- a/src/app.ts",
      "+++ b/src/app.ts",
      "@@ -3,1 +3,1 @@",
      "-two",
      "+TWO",
    ].join("\n");

    const joined = joinGitDiffPages([first, second]);
    const rows = unifiedDiffRows(buildDiffFileModel(joined)).filter((row) => row.kind !== "hunk");

    expect(joined.filter((line) => line.text.startsWith("diff --git "))).toHaveLength(1);
    expect(rows.map((row) => row.text)).toEqual(["one", "ONE", "two", "TWO"]);
  });
});
