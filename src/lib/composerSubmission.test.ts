import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

describe("composer submission lifecycle", () => {
  test("clears a slash submission before awaiting command dispatch", () => {
    const app = readFileSync(resolve(import.meta.dir, "../App.tsx"), "utf8");
    const start = app.indexOf("const dispatchDraftSlashCommand");
    const end = app.indexOf("// SLASH-STAGE-001", start);
    const implementation = app.slice(start, end);

    // COMPOSER-DRAFT-001 replaced `setDraft("")` with `clearDraft(draftKey)`,
    // which commits EMPTY_DRAFT and so clears the staged chip along with the
    // text. The invariant is unchanged: the composer empties before the dispatch
    // is awaited, and a failed dispatch restores it.
    expect(implementation.indexOf("clearDraft(draftKey)")).toBeGreaterThan(-1);
    expect(implementation.indexOf("clearDraft(draftKey)")).toBeLessThan(
      implementation.indexOf("await dispatchComposerSlashSubmission"),
    );
    expect(implementation).toContain("catch");
    expect(implementation).toContain("restoreComposer");
  });
});
