import { expect, test } from "bun:test";
import { insertStagedExtensionToken, type StagedExtensionReference } from "./extensionsStore";

test("replacing a picker query preserves later stable extension references", () => {
  const existing: StagedExtensionReference = {
    id: "quality:checklist",
    kind: "skill",
    namespace: "quality",
    name: "checklist",
    tokenText: "$quality:checklist",
    digest: "skill-digest",
    registryRevision: 7,
    invocationId: "selection-old",
    start: 17,
    end: 35,
  };
  const selected: Omit<StagedExtensionReference, "start" | "end"> = {
    id: "quality:review",
    kind: "command",
    namespace: "quality",
    name: "review",
    tokenText: "/quality:review",
    digest: "command-digest",
    registryRevision: 8,
  };

  const result = insertStagedExtensionToken("hello /rev after $quality:checklist", [existing], 6, 10, selected);

  expect(result.text).toBe("hello /quality:review after $quality:checklist");
  expect(result.caret).toBe(21);
  expect(result.invocations).toEqual([
    { ...selected, start: 6, end: 21 },
    { ...existing, start: 28, end: 46 },
  ]);
});
