import { describe, expect, test } from "vitest";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { PermissionPromptCard } from "./PermissionPrompt";
import { buildPermissionPromptView } from "./permissionPromptModel";
import type { PermissionRequestEvent } from "../stores/permissionStore";

// The backend always sends the classifier's generic title/risk. The modal's job
// is to decide when they are worth screen space — not to stop receiving them.
function request(overrides: Partial<PermissionRequestEvent> = {}): PermissionRequestEvent {
  return {
    type: "permissionRequested",
    requestId: "req-1",
    sessionId: "session-1",
    actionType: "read",
    actionClass: "read",
    description: "Tool call: read_file",
    toolName: "read_file",
    userFacingTitle: "Read local state",
    userFacingRisk: "Normal read-only access.",
    reason: "read-only tool",
    appAssessmentText: "read-only tool",
    protectedBoundary: false,
    actionLabel: "Read AGENTS.md",
    standingGrant: { label: "Read local files", command: null, cwd: null },
    agentIntentAvailable: true,
    agentIntentText: "Read the user-requested AGENTS.md file exactly as requested.",
    targetView: {
      summary: "Read AGENTS.md",
      path: "C:\\Users\\alice\\.codex\\AGENTS.md",
    },
    ...overrides,
  } as PermissionRequestEvent;
}

function render(event: PermissionRequestEvent): string {
  return renderToStaticMarkup(
    createElement(PermissionPromptCard, {
      activeRequest: event,
      respondToPermission: async () => {},
    }),
  );
}

describe("ordinary permission requests are quiet", () => {
  test("an unscoped operator request does not offer a chat-session grant", () => {
    const markup = render(request({ sessionId: null, toolName: "language_server_download" }));
    expect(markup).not.toContain("data-permission-allow-session");
    expect(markup).toContain("data-permission-allow");
  });

  test("a read shows the action, the path, and the agent's reason — and nothing else", () => {
    const markup = render(request());

    expect(markup).toContain("Read AGENTS.md");
    expect(markup).toContain('data-permission-detail="path"');
    expect(markup).toContain("C:\\Users\\alice\\.codex\\AGENTS.md");
    expect(markup).toContain("Agent&#x27;s reason: ");
    expect(markup).toContain("Read the user-requested AGENTS.md file exactly as requested.");

    // The classifier's generic vocabulary adds nothing over "Read AGENTS.md".
    expect(markup).not.toContain("Read local state");
    expect(markup).not.toContain("read-only tool");
    expect(markup).not.toContain("Normal read-only access.");
    // The action title already says what the target section used to head.
    expect(markup).not.toContain(">Target<");
    expect(markup).not.toContain("data-permission-warning");
  });

  test("a write follows the same compact shape", () => {
    const markup = render(
      request({
        actionType: "write",
        toolName: "write_file",
        actionLabel: "Write notes.md",
        standingGrant: { label: "Write local files", command: null, cwd: null },
        userFacingTitle: "Local file write",
        userFacingRisk: "Normal workspace change.",
        targetView: { summary: "Write notes.md", path: "E:\\project\\notes.md" },
      }),
    );

    expect(markup).toContain("Write notes.md");
    expect(markup).toContain("E:\\project\\notes.md");
    expect(markup).not.toContain("Local file write");
    expect(markup).not.toContain("Normal workspace change.");
    expect(markup).not.toContain("data-permission-warning");
  });

  test("a search states the query and path once, in the title, not twice", () => {
    const markup = render(
      request({
        actionType: "search_list",
        toolName: "search_files",
        actionLabel: 'Search "todo" in E:\\project',
        standingGrant: { label: "Search / list local files", command: null, cwd: null },
        userFacingTitle: "Search / list local state",
        userFacingRisk: "Normal read-only access.",
        targetView: {
          summary: 'Searched "todo" in E:\\project',
          query: "todo",
          path: "E:\\project",
        },
      }),
    );

    expect(markup).toContain("Search &quot;todo&quot; in E:\\project");
    expect(markup).not.toContain("Searched &quot;todo&quot;");
    // The title already carries both, so neither is reprinted underneath it.
    expect(markup).not.toContain('data-permission-detail="query"');
    expect(markup).not.toContain('data-permission-detail="path"');
    expect(markup).not.toContain("Search / list local state");
    expect(markup).not.toContain("data-permission-warning");
  });

  test("a run states the command once, in the title, and shows the folder beneath it", () => {
    const markup = render(
      request({
        actionType: "run",
        toolName: "run_command",
        actionLabel: "Run cargo test",
        standingGrant: { label: "Run local tools", command: "cargo test", cwd: "E:\\project" },
        userFacingTitle: "Local command",
        userFacingRisk: "Normal workspace change.",
        targetView: {
          summary: "Ran cargo test",
          commandPreview: "cargo test",
          cwd: "E:\\project",
        },
      }),
    );

    expect(markup).toContain("Run cargo test");
    expect(markup).not.toContain("Ran cargo test");
    // The command is in the title; repeating it in a code block below says
    // nothing new. The folder is not in the title, so it stays.
    expect(markup).not.toContain('data-permission-detail="Command"');
    expect(markup).toContain('data-permission-detail="Runs from"');
    expect(markup).toContain("E:\\project");
    expect(markup).not.toContain("data-permission-warning");
  });

  test("a detail the title does not already contain is never dropped", () => {
    const view = buildPermissionPromptView(request());
    // "Read AGENTS.md" carries the basename only, so the full path survives.
    expect(view.targetDetails.map((entry) => entry.label)).toEqual(["path"]);
  });
});

describe("verified LSP launch permission context", () => {
  test("shows purpose, project, operation, and scope while collapsing exact launch details", () => {
    const rawCommand = '"\\\\?\\C:\\Users\\sampleuser\\.codedweller\\flint-symbols\\symbols\\components\\node-runtime\\v24.19.0\\windows-x86_64\\node.exe" "C:\\managed\\typescript-language-server\\cli.mjs" --stdio';
    const markup = render(request({
      actionType: "run",
      actionClass: "run",
      toolName: "language_server_launch",
      actionLabel: "Run TypeScript language server for get_symbols_overview",
      protectedBoundary: false,
      userFacingTitle: "Run TypeScript language server",
      userFacingRisk: "Run for this read-only query; no Write permission is added.",
      standingGrant: {
        label: "Run local tools",
        command: rawCommand,
        cwd: "C:\\managed\\project",
      },
      targetView: {
        summary: "Run TypeScript language server for get_symbols_overview",
        commandPreview: rawCommand,
        presentation: {
          languageServer: "TypeScript language server",
          purpose: "Return language-aware symbols for the selected project.",
          project: "cd-live-flint-20261027",
          operation: "get_symbols_overview",
          permissionScope: "Run this call only; no Write permission is added.",
          technicalDetails: [
            { label: "Executable", value: "C:\\Users\\sampleuser\\.codedweller\\flint-symbols\\symbols\\components\\node-runtime\\v24.19.0\\windows-x86_64\\node.exe" },
            { label: "Executable SHA-256", value: "c".repeat(64) },
            { label: "Server component", value: "typescript-language-server@5.3.0" },
          ],
        },
      } as unknown as PermissionRequestEvent["targetView"],
    }));

    expect(markup).toContain("Language server:");
    expect(markup).toContain("TypeScript language server");
    expect(markup).toContain("Purpose:");
    expect(markup).toContain("Return language-aware symbols for the selected project.");
    expect(markup).toContain("Project:");
    expect(markup).toContain("cd-live-flint-20261027");
    expect(markup).toContain("Operation:");
    expect(markup).toContain("get_symbols_overview");
    expect(markup).toContain("Permission scope:");
    expect(markup).toContain("Run this call only; no Write permission is added.");
    const technicalDetails = markup.indexOf("data-permission-technical-details");
    expect(technicalDetails).toBeGreaterThanOrEqual(0);
    const visibleMarkup = markup.replace(
      /<details[^>]*data-permission-technical-details[^>]*>[\s\S]*?<\/details>/,
      "",
    );
    expect(visibleMarkup).not.toContain("node.exe");
    expect(visibleMarkup).not.toContain("cli.mjs");
    expect(visibleMarkup).not.toContain(rawCommand);
    expect(visibleMarkup).toContain(
      "Always allow TypeScript language server for get_symbols_overview in cd-live-flint-20261027",
    );
    expect(markup.indexOf("node.exe")).toBeGreaterThan(technicalDetails);
    const commandDetail = markup.indexOf('data-permission-technical-detail="Command"');
    expect(commandDetail).toBeGreaterThan(technicalDetails);
    expect(markup.indexOf("cli.mjs")).toBeGreaterThan(commandDetail);
    expect(markup).not.toContain('data-permission-detail="Command"');
  });
});

describe("a missing agent reason removes the row", () => {
  test("no reason row and no substitute text", () => {
    const markup = render(
      request({
        agentIntentAvailable: false,
        agentIntentText: undefined,
        agentIntent: undefined,
      }),
    );

    expect(markup).toContain("Read AGENTS.md");
    expect(markup).toContain("C:\\Users\\alice\\.codex\\AGENTS.md");
    expect(markup).not.toContain("data-permission-agent-intent");
    expect(markup).not.toContain("Agent&#x27;s reason");
    expect(markup).not.toContain("Reason unavailable");
    // Classifier prose is not a stand-in for an explanation the agent did not give.
    expect(markup).not.toContain("read-only tool");
    expect(markup).not.toContain("No agent-stated intent");
  });

  test("an empty agent reason string is treated as absent", () => {
    const view = buildPermissionPromptView(request({ agentIntentText: "   " }));
    expect(view.agentIntentAvailable).toBe(false);
    expect(view.agentIntentText).toBe("");
  });

  test("an optional field's absence is not a degraded payload", () => {
    // The agent reason is optional by design, and the classifier's own `reason`
    // is no longer rendered anywhere — neither absence is a backend gap, so
    // neither may raise the missing-fields diagnostic.
    const view = buildPermissionPromptView(
      request({ agentIntentAvailable: false, agentIntentText: undefined, reason: undefined }),
    );
    expect(view.missingFields).toEqual([]);
  });
});

describe("classifier warnings are exceptional and prominent", () => {
  test("a protected location keeps its classifier-owned warning", () => {
    const markup = render(
      request({
        actionType: "write",
        toolName: "write_file",
        actionLabel: "Write permissions.json",
        standingGrant: { label: "Code Dweller configuration", command: null, cwd: null },
        protectedBoundary: true,
        matchedBoundary: "app-config-authority",
        userFacingTitle: "Protected app config change",
        userFacingRisk: "Recommended: deny — this touches sensitive app/security information.",
        targetView: {
          summary: "Write permissions.json",
          path: "C:\\Users\\alice\\.codedweller\\config\\permissions.json",
        },
      }),
    );

    expect(markup).toContain('data-permission-warning="true"');
    expect(markup).toContain('data-permission-protected="true"');
    expect(markup).toContain("Protected app config change");
    expect(markup).toContain("this touches sensitive app/security information");
    // The concrete action still leads.
    expect(markup).toContain("Write permissions.json");
  });

  test("a protected action keeps its classifier-owned warning", () => {
    const markup = render(
      request({
        actionType: "external_irreversible",
        toolName: "run_command",
        actionLabel: "Run git push origin main",
        standingGrant: {
          label: "External irreversible actions",
          command: "git push origin main",
          cwd: "E:\\project",
        },
        protectedBoundary: true,
        matchedBoundary: "external-irreversible",
        userFacingTitle: "External irreversible action",
        userFacingRisk: "Recommended: deny — this cannot be undone locally.",
        targetView: {
          summary: "Ran git push origin main",
          commandPreview: "git push origin main",
          cwd: "E:\\project",
        },
      }),
    );

    expect(markup).toContain('data-permission-warning="true"');
    expect(markup).toContain("External irreversible action");
    expect(markup).toContain("this cannot be undone locally");
  });

  // The recognized-Run lane: Flint understood the program but not the payload's
  // consequential effects. This is NOT the opaque `unknown_execution` lane — the
  // action class stays `run` and the boundary is `unresolved-execution-effects`,
  // which is exactly the fixture shape a test of this case has to use.
  test("recognized execution with unresolved effects keeps its classifier-owned warning", () => {
    const event = request({
      actionType: "run",
      actionClass: "run",
      toolName: "run_command",
      actionLabel: "Run python tools/script.py",
      // This boundary has no registry category, so the backend sends no label.
      standingGrant: { label: null, command: "python tools/script.py", cwd: "E:\\project" },
      protectedBoundary: true,
      matchedBoundary: "unresolved-execution-effects",
      userFacingTitle: "Run Python script with unresolved effects?",
      userFacingRisk:
        "The local program is recognized, but consequential payload effects remain unresolved.",
      agentIntentText: "Update the project's version number before creating the release.",
      targetView: {
        summary: "Ran python tools/script.py",
        commandPreview: "python tools/script.py",
        cwd: "E:\\project",
      },
    });
    const markup = render(event);

    expect(markup).toContain('data-permission-warning="true"');
    expect(markup).toContain('data-permission-protected="true"');
    expect(markup).toContain("Run Python script with unresolved effects?");
    expect(markup).toContain("consequential payload effects remain unresolved");
    // The plain-language explanation and the concrete action both survive.
    expect(markup).toContain("Run python tools/script.py");
    expect(markup).toContain("Update the project&#x27;s version number before creating the release.");
    // A boundary with no registry identity is never given a borrowed name.
    expect(buildPermissionPromptView(event).standing.label).toBeNull();
  });

  test("the agent's reason stays visible alongside a warning", () => {
    const markup = render(
      request({
        actionType: "write",
        actionLabel: "Write permissions.json",
        protectedBoundary: true,
        userFacingTitle: "Protected app config change",
        userFacingRisk: "Recommended: deny — this touches sensitive app/security information.",
        agentIntentText: "Update the requested Code Dweller configuration.",
        targetView: { summary: "Write permissions.json", path: "C:\\config\\permissions.json" },
      }),
    );

    expect(markup).toContain('data-permission-agent-intent="true"');
    expect(markup).toContain("Update the requested Code Dweller configuration.");
    expect(markup).toContain('data-permission-warning="true"');
    // The warning is rendered after the agent's explanation, so a persuasive
    // reason cannot be the last thing read before the buttons.
    expect(markup.indexOf("data-permission-warning")).toBeGreaterThan(
      markup.indexOf("data-permission-agent-intent"),
    );
  });
});

describe("the standing checkbox describes what it would actually grant", () => {
  test("a capability grant names the canonical registry label", () => {
    const markup = render(request());

    expect(markup).toContain("Add &quot;Read local files&quot; to global Standing Permissions");
    expect(markup).toContain("Allows this capability");
    expect(markup).not.toContain("Add &quot;Read local state&quot;");
  });

  test("each capability carries its own registry label through unchanged", () => {
    for (const label of [
      "Read local files",
      "Search / list local files",
      "Write local files",
      "Run local tools",
      "Browsing",
      "Network access",
    ]) {
      const view = buildPermissionPromptView(
        request({ standingGrant: { label, command: null, cwd: null } }),
      );
      expect(view.standing.label).toBe(label);
    }
  });

  // A run_command standing grant is keyed to the exact command in the exact
  // folder. Naming the capability would promise the whole of Run.
  test("a command-scoped grant names the command and folder, not the capability", () => {
    const markup = render(
      request({
        actionType: "run",
        toolName: "run_command",
        actionLabel: "Run cargo test",
        standingGrant: {
          label: "Run local tools",
          command: "cargo test",
          cwd: "E:\\sample_project",
        },
        targetView: { summary: "Ran cargo test", commandPreview: "cargo test", cwd: "E:\\sample_project" },
      }),
    );

    expect(markup).toContain("Always allow &quot;cargo test&quot; in E:\\sample_project");
    expect(markup).toContain("Allows this exact command in this exact folder");
    // It must not read as a grant of the whole Run capability.
    expect(markup).not.toContain("Add &quot;Run local tools&quot; to global Standing Permissions");
    expect(markup).not.toContain("Allows this capability");
    // The permanence copy is unchanged.
    expect(markup).toContain("Permanent and app-wide");
    expect(markup).toContain("every session, including after Code Dweller restarts");
  });

  test("without a backend label the checkbox names no capability at all", () => {
    const markup = render(
      request({ standingGrant: { label: null, command: null, cwd: null } }),
    );

    expect(markup).toContain("Add this permission to global Standing Permissions");
    expect(markup).not.toContain("Read local state");
  });
});

describe("a vaulted-credential spend never offers a standing grant", () => {
  test("a session-ceiling prompt offers once, this session, or deny", () => {
    const markup = render(
      request({
        actionType: "credentials_secrets",
        actionClass: "credentials_secrets",
        actionLabel: "Use a vaulted github-token for https://api.github.com",
        grantScopeCeiling: "session",
      }),
    );

    expect(markup).not.toContain("data-permission-standing-toggle");
    expect(markup).not.toContain("Standing Permission");
    expect(markup).toContain("data-permission-allow");
    expect(markup).toContain("data-permission-allow-session");
    expect(markup).toContain("data-permission-deny");
  });

  test("ordinary prompts keep the standing option", () => {
    expect(render(request())).toContain("data-permission-standing-toggle");
  });
});

describe("the cleanup does not touch permission decisions", () => {
  test("the grant key and action routing are carried through untouched", () => {
    const event = request({ actionType: "read", actionClass: "read" });
    const markup = render(event);

    expect(markup).toContain('data-permission-action="read"');
    expect(markup).toContain('data-permission-session-id="session-1"');
    expect(markup).toContain("data-permission-allow");
    expect(markup).toContain("data-permission-allow-session");
    expect(markup).toContain("data-permission-deny");
    expect(markup).toContain("data-permission-deny-with-context");
    // The view model reads the payload; it never rewrites it.
    expect(event.actionType).toBe("read");
    expect(event.protectedBoundary).toBe(false);
  });

  test("backend richness diagnostics still track the fields the modal renders", () => {
    const view = buildPermissionPromptView(request());
    expect(view.missingFields).toEqual([]);

    const degraded = buildPermissionPromptView(
      request({ userFacingTitle: undefined, userFacingRisk: undefined }),
    );
    expect(degraded.missingFields).toEqual(["userFacingTitle", "userFacingRisk"]);
    // A degraded payload still shows the concrete action rather than a blank card.
    expect(degraded.title).toBe("Read AGENTS.md");
  });
});
