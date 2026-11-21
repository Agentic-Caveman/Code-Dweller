import { describe, expect, test } from "bun:test";
import { createElement } from "react";
import { readFileSync } from "node:fs";
import { renderToStaticMarkup } from "react-dom/server";
import { PermissionPromptCard } from "../src/components/PermissionPrompt";
import type { PermissionRequestEvent } from "../src/stores/permissionStore";

const request: PermissionRequestEvent = {
  type: "permissionRequested",
  requestId: "standing-copy-1",
  sessionId: "sess-standing-copy",
  actionType: "action:read-file",
  description: "Read a file",
  userFacingTitle: "Inspect local project files",
  userFacingRisk: "Reads files inside the current workspace only.",
  reason: "The assistant needs to inspect the repository.",
  // What the backend projects for this grant key: a plain capability grant, no
  // command scoping. The classifier's `userFacingTitle` above is deliberately
  // different, so a regression back to it would be visible here.
  standingGrant: { label: "Read local files", command: null, cwd: null },
  targetView: { path: "C:/repo/App.tsx", cwd: "C:/repo", summary: "Read App.tsx" },
};

describe("standing permission copy", () => {
  test("distinguishes one-call, session, and permanent global approval scopes", () => {
    const markup = renderToStaticMarkup(
      createElement(PermissionPromptCard, {
        activeRequest: request,
        respondToPermission: async () => undefined,
      }),
    );
    const source = readFileSync(new URL("../src/components/PermissionPrompt.tsx", import.meta.url), "utf8");

    expect(markup).toContain("Add &quot;Read local files&quot; to global Standing Permissions");
    expect(markup).not.toContain("Add &quot;Inspect local project files&quot;");
    expect(markup).toContain("Permanent and app-wide");
    expect(markup).toContain("every session, including after Code Dweller restarts");
    // The approved copy uses an arrow. The ASCII ">" this asserted was a
    // workaround for a hidden duplicate span carrying the real wording; both
    // are gone.
    expect(markup).toContain("Settings → Permissions under Standing Permissions");
    expect(source).not.toContain('style={{ display: "none" }}');
    expect(markup).toContain("title=\"Allow this call once\"");
    expect(markup).toContain("Always Allow for This Session");
    expect(markup).toContain("until Code Dweller closes");
    expect(source).toContain("standingChecked ? \"Add Standing Permission & Allow\" : \"Allow\"");
  });
});
