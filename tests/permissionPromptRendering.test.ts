import { beforeEach, describe, expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import {
  buildPermissionPromptView,
  permissionAllowDecision,
  permissionDenyContext,
} from "../src/components/permissionPromptModel";
import { PermissionPromptCard } from "../src/components/PermissionPrompt";
import { usePermissionStore, type PermissionRequestEvent } from "../src/stores/permissionStore";

const richRequest: PermissionRequestEvent = {
  type: "permissionRequested",
  requestId: "toolperm-rich-1",
  actionType: "action:read-file",
  actionClass: "action:read-file",
  description: "Tool call: read_file",
  toolName: "read_file",
  toolCallId: "call-rich-1",
  userFacingTitle: "Inspect local project files",
  userFacingRisk: "Reads files inside the current workspace only.",
  reason: "The assistant needs to inspect the chat renderer before editing it.",
  targetView: {
    path: "E:\\code_dweller_tauri_dev\\src\\App.tsx",
    cwd: "E:\\code_dweller_tauri_dev",
    commandPreview: "Get-Content src\\App.tsx",
    query: "ToolTimelineBlock",
    summary: "Read App.tsx",
  },
};

beforeEach(() => {
  usePermissionStore.setState({
    requests: [],
    security: null,
    standing: {},
  });
});

describe("PermissionPrompt rich backend fields", () => {
  test("renders the concrete action and every target detail the backend sent", () => {
    const markup = renderToStaticMarkup(
      createElement(PermissionPromptCard, {
        activeRequest: richRequest,
        respondToPermission: async () => undefined,
      }),
    );

    // The concrete action leads. A payload without `actionLabel` still gets
    // one, because the target summary is the same sentence.
    expect(markup).toContain("Read App.tsx");
    expect(markup).toContain("E:\\code_dweller_tauri_dev\\src\\App.tsx");
    expect(markup).toContain("E:\\code_dweller_tauri_dev");
    expect(markup).toContain("Get-Content src\\App.tsx");
    expect(markup).toContain("ToolTimelineBlock");
    expect(markup).not.toContain(">read file<");
    // The classifier's generic title, and its own reason for classifying, add
    // nothing over "Read App.tsx" on an ordinary request.
    expect(markup).not.toContain("Inspect local project files");
    expect(markup).not.toContain("The assistant needs to inspect the chat renderer before editing it.");
  });

  test("the classifier's reason is never shown in place of an agent explanation", () => {
    const markup = renderToStaticMarkup(
      createElement(PermissionPromptCard, {
        activeRequest: {
          ...richRequest,
          reason: "command effect could not be classified",
          agentIntent: undefined,
        } as PermissionRequestEvent,
        respondToPermission: async () => undefined,
      }),
    );

    expect(markup).not.toContain("The agent says this is trying to: command effect could not be classified");
    // With no agent reason there is no reason row at all, and classifier prose
    // is not promoted into the empty slot.
    expect(markup).not.toContain("command effect could not be classified");
    expect(markup).not.toContain("data-permission-agent-intent");
  });

  test("missing backend-rich fields produce explicit fallback and a diagnostic", () => {
    const diagnostics: string[] = [];
    const view = buildPermissionPromptView(
      {
        type: "permissionRequested",
        requestId: "toolperm-missing-1",
        actionType: "process:run-command",
        description: "Tool call: run_command",
      },
      (message) => diagnostics.push(message),
    );

    expect(view.title).toBe("Missing permission title");
    expect(view.targetDetails).toEqual([{ label: "targetView", value: "Missing target details" }]);
    // Nothing matched a boundary, so there is no warning to render even on a
    // payload this degraded.
    expect(view.warning).toBeNull();
    // `reason` is not listed: the modal no longer renders the classifier's own
    // reason anywhere, so its absence is not a degraded payload.
    expect(view.missingFields).toEqual(["userFacingTitle", "userFacingRisk", "targetView"]);
    expect(diagnostics).toEqual([
      "[permission-prompt] Missing backend-rich permission fields: userFacingTitle, userFacingRisk, targetView",
    ]);
  });

  test("allowed and denied decisions still route to the existing permission decisions", () => {
    expect(permissionAllowDecision("allow")).toBe("allow");
    expect(permissionAllowDecision("session")).toBe("session");
    expect(permissionAllowDecision("standing")).toBe("standing");
    expect(permissionDenyContext("  do not read that file  ")).toBe("do not read that file");
    expect(permissionDenyContext("   ")).toBeUndefined();
  });
});
