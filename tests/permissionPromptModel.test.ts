import { describe, expect, test } from "bun:test";
import { buildPermissionPromptView } from "../src/components/permissionPromptModel";

describe("permission prompt model", () => {
  // Classifier debug vocabulary must never reach the user verbatim. It used to
  // be kept out of the old always-on assessment line; now that ordinary
  // requests carry no classifier copy at all, the same guard belongs on the
  // warning body, which is the only place classifier risk text still renders.
  test("debug classifier risk is rewritten in plain language inside the warning", () => {
    const view = buildPermissionPromptView({
      type: "permissionRequested",
      requestId: "perm-2",
      actionType: "unknown_execution",
      actionClass: "unknown_execution",
      description: "Run command",
      protectedBoundary: true,
      userFacingTitle: "Unrecognized command",
      userFacingRisk: "opaque inline / encoded / piped-download execution",
      reason: "This searches source files for timeline status handling.",
      targetView: { summary: "Search source files", query: "execution_failed" },
      agentIntentText: "Find the status mapping.",
      agentIntentAvailable: true,
    });

    expect(view.warning).not.toBeNull();
    expect(view.warning?.title).toBe("Unrecognized command");
    expect(view.warning?.body).toBe("Code Dweller cannot clearly classify this command.");
    expect(view.warning?.body).not.toContain("opaque");
  });

  test("an ordinary request carries no classifier copy at all", () => {
    const view = buildPermissionPromptView({
      type: "permissionRequested",
      requestId: "perm-3",
      actionType: "search_list",
      actionClass: "search_list",
      description: "Search files",
      protectedBoundary: false,
      userFacingTitle: "Search / list local state",
      userFacingRisk: "Normal read-only access.",
      reason: "search/list tool",
      actionLabel: 'Search "execution_failed" in E:\\project',
      targetView: {
        summary: 'Searched "execution_failed" in E:\\project',
        query: "execution_failed",
        path: "E:\\project",
      },
      agentIntentText: "Find the status mapping.",
      agentIntentAvailable: true,
    });

    expect(view.warning).toBeNull();
    expect(view.title).toBe('Search "execution_failed" in E:\\project');
    // The title already carries the query and the path, so neither is reprinted
    // as a target row and the target section renders nothing at all.
    expect(view.targetDetails).toEqual([]);
    expect(view.agentIntentText).toBe("Find the status mapping.");
  });
});
