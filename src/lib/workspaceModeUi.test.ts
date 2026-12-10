import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";

function source(path: string): string {
  return readFileSync(resolve(import.meta.dir, "..", path), "utf8");
}

describe("F7 mounted workspace controls", () => {
  const app = source("App.tsx");
  const isolationControls = source("components/WorkspaceIsolationControls.tsx");
  const chatHistoryStore = source("stores/chatHistoryStore.ts");

  test("the actual App composer mounts the two-control workspace setup and gates it off subagent surfaces", () => {
    const footerStart = app.indexOf("const MemoizedChatComposerFooter");
    const footerEnd = app.indexOf("function ChatBubble", footerStart);
    const footer = app.slice(footerStart, footerEnd);
    expect(footer).toContain("<WorkspaceSetupControls");

    const bubbleStart = app.indexOf("function ChatBubble");
    const bubbleEnd = app.indexOf("function ContextDetailsPopover", bubbleStart);
    const bubble = app.slice(bubbleStart, bubbleEnd);
    expect(bubble).toContain("mainWorkspaceControls={!sessionAdapter}");

    const controlsStart = app.indexOf("function WorkspaceSetupControls");
    const controlsEnd = app.indexOf("// \"Restore workspace to before this turn\"", controlsStart);
    const controls = app.slice(controlsStart, controlsEnd);
    expect(controls).toContain("<WorkspaceIsolationControls");
    expect(controls).toContain("setSessionWorkspacePolicy");
    expect(controls).toContain("expectedRevision: currentPolicy.revision");
    expect(controls).toContain("surfaceSessionId ?? await ensureSession()");
    expect(controls).toContain("isolateMainAgent: false");
    expect(controls).toContain("isolateMutatingSubagents: false");
    expect(controls).toContain("new_session_compatibility");
    expect(isolationControls).toContain("disabled={busy || bound}");
    expect(controls).toContain("These settings are locked after work starts. Start a new session to change the project or isolation settings.");
  });

  test("a bound cave session offers only the backend-qualified mode recovery", () => {
    expect(app).toContain("authoritativeMain && bound && status?.canRestoreJustChatting === true");
    expect(app).toContain("if (!canPickRoot && !canRestoreJustChatting) return;");
    expect(app).toContain("projectPickerOpen && canRestoreJustChatting");
    expect(app).toContain('data-project-picker-restore-just-chatting="true"');
    expect(app).toContain("projectPickerOpen && canPickRoot");
  });

  test("Just Chatting Project Root browses its own cave without registering a project", () => {
    const drawer = app.slice(app.indexOf("function CodeFilesDrawer"), app.indexOf("function WorkspaceTreeRows"));
    expect(drawer).toContain('state.workspaceSelection === "just_chatting"');
    expect(drawer).toContain("void codeModeWorkspaceTree(surfaceSessionId)");
    expect(drawer).toContain("const visibleTree = justChatting ? caveTree : tree");
    expect(drawer).toContain("const browseRoot = justChatting ? caveTree?.root ?? null : workspaceRoot");
    expect(drawer).toContain('justChatting\n    ? "the_cave"');
    expect(drawer).toContain('data-workspace-root={browseRoot ?? ""}');
    expect(drawer).toContain("!browseRoot && justChatting");
    expect(drawer).not.toContain("setWorkspaceRoot(paths.the_cave)");
  });

  test("an unresolved Select Project state cannot send a Main message", () => {
    expect(app).toContain('workspaceSelection !== "unselected"');
    expect(chatHistoryStore).toContain("Choose a project or Just Chatting before starting this session.");
  });

  test("rejecting a first send without a project leaves its typed draft intact", () => {
    const submitStart = app.indexOf("const handleSubmit = async (event?: FormEvent) => {");
    const submitEnd = app.indexOf("handleSubmitRef.current =", submitStart);
    const submit = app.slice(submitStart, submitEnd);
    const rejection = submit.indexOf('chatStore.getState().workspaceSelection === "unselected"');
    const firstClear = submit.indexOf("clearDraft(draftKey)");
    expect(rejection).toBeGreaterThan(0);
    expect(firstClear).toBeGreaterThan(rejection);
    expect(submit.slice(rejection, firstClear)).toContain('setSendError("Choose a project or Just Chatting before starting this session.");');
    expect(submit.slice(rejection, firstClear)).toContain("return;");
    // The guard also precedes staged extensions, so these cannot consume a
    // draft on the same failed send path.
    expect(submit.indexOf("if (validStagedInvocations.length > 0) {")).toBeGreaterThan(rejection);
  });

  test("background-task event routing survives roster rerenders", () => {
    const layoutStart = app.indexOf("function SessionWorkspaceLayout");
    const layoutEnd = app.indexOf("function MainSessionPanel", layoutStart);
    const layout = app.slice(layoutStart, layoutEnd);
    expect(layout).toContain("const byIdRef = useRef(byId);");
    expect(layout).toContain("const surfacesRef = useRef(surfaces);");
    expect(layout).toContain("byIdRef.current.get(sessionId)");
    expect(layout).toContain("surfacesRef.current.find");
    expect(layout).toContain("}, []);");
  });

  test("the composer tiers its chrome by mode while Project, Isolation and Permissions stay in every mode", () => {
    const footerStart = app.indexOf("const MemoizedChatComposerFooter");
    const footerEnd = app.indexOf("function ChatBubble", footerStart);
    const footer = app.slice(footerStart, footerEnd);
    expect(footer).toContain("<PermissionsChip compact={compact} />");
    expect(footer).toContain("<WorkspaceSetupControls");
    expect(footer).toContain('policy.diffDetail !== "summary" && <DiffReviewChip detail={policy.diffDetail} />');
    expect(footer).toContain("<SubAgentModelPill compact={compact} />");
    // Neither authority control is conditional, and neither is the chosen
    // sub-agent model: it is session state, not mode chrome.
    expect(footer).not.toMatch(/&&\s*<PermissionsChip/);
    expect(footer).not.toMatch(/&&\s*<WorkspaceSetupControls/);
    expect(footer).not.toMatch(/&&\s*<SubAgentModelPill/);
  });

  test("Caveman never switches mode on its own; escalation is an explicit click", () => {
    const paneStart = app.indexOf("function ParentWorkspacePane");
    const paneEnd = app.indexOf("async function sendSubagentSurfaceMessage", paneStart);
    const pane = app.slice(paneStart, paneEnd);
    const switches = pane.match(/setInteractionMode\(/g) ?? [];
    expect(switches).toHaveLength(1);
    expect(pane).toContain('onEscalate={() => void chatStore.getState().setInteractionMode("agentic")');
  });

  test("Main blocker remediation hydrates its own run roster after cold reload", () => {
    const controlsStart = app.indexOf("function WorkspaceSetupControls");
    const controlsEnd = app.indexOf("function DiffReviewChip", controlsStart);
    const controls = app.slice(controlsStart, controlsEnd);
    expect(controls).toContain('status?.ownerKind !== "main_session"');
    expect(controls).toContain("void useAgentRunStore.getState().load(surfaceSessionId)");
    expect(controls).toContain("agentRunsFor(state, surfaceSessionId)");
  });

  test("editor observation paths use the backend effective tree root instead of assuming picker R", () => {
    const store = source("stores/codeModeStore.ts");
    expect(store).toContain("get().tree?.root ?? get().workspaceRoot");
  });

  test("backend takeover reconciliation refreshes the visible workspace projection even without new messages", () => {
    const store = source("stores/chatHistoryStore.ts");
    const reconcileStart = store.indexOf("reconcileSession: async");
    const reconcileEnd = store.indexOf("setInteractionMode:", reconcileStart);
    const reconcile = store.slice(reconcileStart, reconcileEnd);
    expect(reconcile).toContain("workspaceRoot: session.workspaceRoot ?? null");
    expect(reconcile).toContain("activeTakeoverRunId: session.activeTakeoverRunId ?? null");
  });

});
