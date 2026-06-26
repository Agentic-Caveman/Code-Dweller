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
  test("renders backend title, risk, reason, target details, and audit metadata", () => {
    const markup = renderToStaticMarkup(
      createElement(PermissionPromptCard, {
        activeRequest: richRequest,
        respondToPermission: async () => undefined,
      }),
    );

    expect(markup).toContain("Inspect local project files");
    expect(markup).toContain("Reads files inside the current workspace only.");
    expect(markup).toContain("The assistant needs to inspect the chat renderer before editing it.");
    expect(markup).toContain("E:\\code_dweller_tauri_dev\\src\\App.tsx");
    expect(markup).toContain("E:\\code_dweller_tauri_dev");
    expect(markup).toContain("Get-Content src\\App.tsx");
    expect(markup).toContain("ToolTimelineBlock");
    expect(markup).toContain("read_file");
    expect(markup).toContain("call-rich-1");
    expect(markup).toContain("action:read-file");
    expect(markup).not.toContain(">read file<");
  });

  test("backend fallback reason is app assessment, not agent-authored intent", () => {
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
    expect(markup).toContain("No agent intent was provided");
    expect(markup).toContain("Code Dweller assessment");
    expect(markup).toContain("command effect could not be classified");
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
    expect(view.risk).toBe("Missing permission risk");
    expect(view.assessment).toBe("Missing permission reason");
    expect(view.missingFields).toEqual(["userFacingTitle", "userFacingRisk", "reason", "targetView"]);
    expect(diagnostics).toEqual([
      "[permission-prompt] Missing backend-rich permission fields: userFacingTitle, userFacingRisk, reason, targetView",
    ]);
  });

  test("origin provenance is shown in the prompt audit details when present", () => {
    // SEC-ORIGIN-001: the person approving must be able to see whether a user
    // gesture or an agent path requested the protected action.
    const view = buildPermissionPromptView({ ...richRequest, origin: "agent-subprocess" });
    const originDetail = view.auditDetails.find((entry) => entry.label === "origin");
    expect(originDetail?.value).toBe("agent-subprocess");

    const markup = renderToStaticMarkup(
      createElement(PermissionPromptCard, {
        activeRequest: { ...richRequest, origin: "agent-subprocess" },
        respondToPermission: async () => undefined,
      }),
    );
    expect(markup).toContain("agent-subprocess");
  });

  test("allowed and denied decisions still route to the existing permission decisions", () => {
    expect(permissionAllowDecision("allow")).toBe("allow");
    expect(permissionAllowDecision("session")).toBe("session");
    expect(permissionAllowDecision("standing")).toBe("standing");
    expect(permissionDenyContext("  do not read that file  ")).toBe("do not read that file");
    expect(permissionDenyContext("   ")).toBeUndefined();
  });
});
