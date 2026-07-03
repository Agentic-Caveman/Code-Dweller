import { describe, expect, test } from "bun:test";
import { buildPermissionPromptView } from "../src/components/permissionPromptModel";

describe("permission prompt model", () => {
  test("debug classifier risk stays inspectable but is not primary when reason is better", () => {
    const view = buildPermissionPromptView({
      type: "permissionRequested",
      requestId: "perm-2",
      actionType: "action:search-files",
      actionClass: "action:search-files",
      description: "Search files",
      userFacingTitle: "Search source files",
      userFacingRisk: "opaque inline / encoded / piped-download execution",
      reason: "This searches source files for timeline status handling.",
      targetView: { summary: "Search source files", query: "execution_failed" },
      agentIntentText: "Find the status mapping.",
      agentIntentAvailable: true,
    });

    expect(view.assessment).toBe("This searches source files for timeline status handling.");
  });
});
