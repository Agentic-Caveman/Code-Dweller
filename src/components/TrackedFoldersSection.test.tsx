import { describe, expect, test } from "bun:test";
import { renderToStaticMarkup } from "react-dom/server";
import { TrackedFoldersSection } from "./TrackedFoldersSection";
import type { TrackedFolderRecord } from "../ipc/trackedFolders";

const folder: TrackedFolderRecord = {
  id: "other",
  canonicalPath: "E:\\other-project",
  directoryIdentity: "identity",
  addedAt: "2026-09-22T00:00:00Z",
  availability: "available",
  displayName: "other-project",
};

describe("TrackedFoldersSection", () => {
  test("takes no space until another folder is tracked", () => {
    const html = renderToStaticMarkup(
      <TrackedFoldersSection folders={[]} busy={false} error={null} onRemove={() => {}} />,
    );
    expect(html).toBe("");
  });

  test("shows tracked folders without repeating the add control", () => {
    const html = renderToStaticMarkup(
      <TrackedFoldersSection folders={[folder]} busy={false} error={null} onRemove={() => {}} />,
    );
    expect(html).toContain("Tracked folders");
    expect(html).toContain("other-project");
    expect(html).toContain("Read-only");
    expect(html).not.toContain("data-tracked-folder-add");
  });
});
