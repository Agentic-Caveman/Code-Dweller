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

  test("the mounted path explains workspace ownership without exposing R/M/W jargon and invokes Main finalization", () => {
    const controlsStart = app.indexOf("function WorkspaceSetupControls");
    const controlsEnd = app.indexOf("// \"Restore workspace to before this turn\"", controlsStart);
    const controls = app.slice(controlsStart, controlsEnd);
    expect(controls).toContain("Project:");
    expect(controls).toContain("Main workspace:");
    expect(controls).toContain("Working in now:");
    expect(isolationControls).toContain("Its changes stay separate until you or Main accepts them.");
    expect(app).toContain("share it by default");
    expect(app).toContain('return "Direct · Shared";');
    expect(app).toContain('return "Direct · Isolated";');
    expect(app).toContain('return "Private · Shared";');
    expect(app).toContain('return "Private · Isolated";');
    expect(controls).toContain("status ? status.projectRoot : root");
    expect(controls).toContain("Apply Main changes to project");
    expect(controls).not.toContain("Project association (R)");
    expect(controls).not.toContain("M → R");
    expect(controls).not.toContain("W → R");
    expect(controls).not.toContain("W → M");
    expect(controls).toContain("assignment.custodyRunSessionId");
    expect(controls).not.toContain("data-workspace-effective-root=");
    expect(controls).toContain("integrateMainChanges(sessionId)");
    expect(controls).toContain("discardMainWorktree(sessionId)");
    expect(controls).toContain("mainWorkspace.blockers");
    expect(controls).toContain('data-main-blocker-action="stop"');
    expect(controls).toContain('data-main-blocker-action="discard-result"');
    expect(controls).toContain('data-main-blocker-action="discard-stopped"');
    expect(controls).toContain('data-main-blocker-action="discard-takeover"');
    expect(controls).toContain("stopAgentRun");
    expect(controls).toContain("discardAgentRun");
    expect(controls).toContain("discardStoppedAgentRun");
    expect(controls).toContain("discardTakeoverAgentRun");
    expect(controls).toContain('data-main-finalization-action="integrate"');
  });

  test("project selection stays separate from workspace-isolation chrome", () => {
    const controlsStart = app.indexOf("function WorkspaceSetupControls");
    const controlsEnd = app.indexOf('// "Restore workspace to before this turn"', controlsStart);
    const controls = app.slice(controlsStart, controlsEnd);
    const rootHandlerStart = controls.indexOf("const handleRootClick");
    const rootHandlerEnd = controls.indexOf("const updatePolicyFlag", rootHandlerStart);
    const rootHandler = controls.slice(rootHandlerStart, rootHandlerEnd);

    expect(rootHandler).toContain("setProjectPickerOpen((value) => !value)");
    expect(rootHandler).toContain("const picked = await pickWorkspaceRoot()");
    expect(rootHandler).toContain("await setWorkspaceRoot(workspaceRoot)");
    expect(rootHandler).toContain("await selectJustChatting()");
    expect(rootHandler).toContain("ownerSessionId = await ensureSession()");
    expect(rootHandler).toContain("setRootError(workspaceSetupErrorMessage(error))");
    expect(rootHandler).not.toContain("setModeOpen(true)");
    // Project Root automatically opens only for Agentic Caveman and Code
    // Dweller. Caveman's ordinary chat interface remains unchanged.
    expect(controls).toContain('openPanelDocked("projectRoot", ownerSessionId)');
    expect(controls).toContain('modeExperiencePolicy(chipChatStore.getState().interactionMode).workspaceInterface === "coding"');
    expect(rootHandler).toContain("await openProjectRootForSelectedMode(ownerSessionId)");
    expect(controls).toContain("Locked after work starts.");
    expect(app).toContain("This project is locked because work has already started.");
  });

  test("project picker shows recent projects plus Open folder and Just Chatting", () => {
    const controlsStart = app.indexOf("function WorkspaceSetupControls");
    const controlsEnd = app.indexOf('// "Restore workspace to before this turn"', controlsStart);
    const controls = app.slice(controlsStart, controlsEnd);
    const pickerStart = controls.indexOf('data-project-picker="true"');
    const pickerEnd = controls.indexOf('data-project-picker-open-folder="true"', pickerStart);
    const picker = controls.slice(pickerStart, pickerEnd);
    expect(app).toContain('return fallbackRoot ? workspacePrimaryLabel(fallbackRoot, null).label : "select project";');
    expect(controls).toContain("recentProjects(projects, sessions, 6)");
    expect(controls).toContain('data-project-picker="true"');
    expect(controls).toContain('data-project-picker-recent={project.workspaceRoot}');
    expect(controls).toContain('data-project-picker-open-folder="true"');
    expect(controls).toContain("Open folder…");
    expect(controls).toContain('data-project-picker-just-chatting="true"');
    expect(controls).toContain("Just Chatting");
    expect(picker).not.toContain("ProjectLspCheckbox");
    expect(picker).not.toContain("ProjectLspComponentsPanel");
    expect(controls).not.toContain("data-project-picker-review-rename");
    expect(controls).not.toContain("ProjectLspRenameReview");
    expect(picker).not.toContain('title="Per-project language-aware code tools"');
    expect(controls).toContain('workspaceSelection === "just_chatting"');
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

  test("the Workspace pane renders the projection, not a permanent capability inventory", () => {
    const paneStart = app.indexOf("function ParentWorkspacePane");
    const paneEnd = app.indexOf("async function sendSubagentSurfaceMessage", paneStart);
    const pane = app.slice(paneStart, paneEnd);
    expect(pane).toContain("projectWorkspacePanel(");
    expect(pane).toContain("<WorkspaceCard");
    // Disclosure is the session's remembered choice, never a mode default.
    expect(pane).toContain("disclosure.sections[section.id] ?? section.defaultOpen");
    for (const dead of ['title="Environment"', 'title="Inputs"', 'title="Files"', 'title="Workstation"', "No Subagents yet.", "No recorded sources."]) {
      expect(pane).not.toContain(dead);
    }
    // R/M/W jargon is gone from normal presentation.
    expect(pane).not.toContain('"project R"');
    expect(pane).not.toContain('"isolated M"');
    expect(pane).not.toContain('"takeover W"');
    // The lightweight card receives session truth and presentation choices.
    // Its mounted behavior tests cover row budgets and intentional scrolling.
    expect(pane).toContain("<WorkspacePaneMenu");
    expect(pane).toContain("expandedSections: disclosure.expandedSections");
    expect(pane).toContain("useWorkspaceCodeHydration(Boolean(projectRoot))");
    expect(pane).toContain("added: gitStatus.addedLines, removed: gitStatus.removedLines");
    expect(pane).toContain("<BranchPicker");
    expect(pane).toContain("<WorkspaceGitModal");
    expect(pane).not.toContain("<AgentRunRail");
  });

  test("resolved historical workers do not light the closed Workspace toggle", () => {
    const panelStart = app.indexOf("function MainSessionPanel");
    const panelEnd = app.indexOf("/**\n * The workstation overflow menu.", panelStart);
    const panel = app.slice(panelStart, panelEnd);
    expect(panel).toContain(".map(toWorkspaceRunInput)");
    expect(panel).toContain('classifyRun(run).lifecycle !== "historical"');
  });

  test("background-task opens a separate docked grid view without opening the Workspace card", () => {
    expect(app).toContain('id: "backgroundTasks", kind: "backgroundTasks"');
    expect(app).toContain('surface.kind === "backgroundTasks"');
    expect(app).toContain('<BackgroundTasksSection');
    expect(app).not.toContain('backgroundTasksOpen={backgroundTasksOpen}');
    const attentionRoute = app.slice(app.indexOf('const openBackgroundTask = useCallback'), app.indexOf('const panelRoute = getDetachedPanelRoute();'));
    expect(attentionRoute).not.toContain('setPaneOpen(');
    expect(attentionRoute).toContain('queueBackgroundTaskOpen(');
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

  test("ready-for-review actions are selected from Worker Result sourceDisposition, not global policy", () => {
    const actionsStart = app.indexOf("function WorkstationRunActions");
    const actionsEnd = app.indexOf("function MainSessionPanel", actionsStart);
    const actions = app.slice(actionsStart, actionsEnd);
    expect(actions).toContain("activeRun.run.detail?.result.sourceDisposition");
    expect(actions).toContain('"pending_private_integration"');
    expect(actions).toContain('"already_in_effective_workspace"');
    expect(actions).toContain('"no_source_changes"');
    expect(actions).toContain('"Integrate & accept"');
    expect(actions).toContain('"Acknowledge"');
    expect(actions).toContain("discardAgentRun");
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

  test("Project Root names the effective workspace without exposing managed paths or redundant status copy", () => {
    const drawerStart = app.indexOf("function CodeFilesDrawer");
    const drawerEnd = app.indexOf("function WorkspaceTreeRows", drawerStart);
    const drawer = app.slice(drawerStart, drawerEnd);
    expect(drawer).toContain("sessionWorkspaceStatus(surfaceSessionId)");
    expect(drawer).toContain("projectedAssignment?.effectiveRoot ?? tree?.root ?? workspaceRoot");
    expect(drawer).not.toContain("Project:");
    expect(drawer).not.toContain("Working in:");
    expect(drawer).toContain("Private workspace");
    expect(drawer).toContain("Isolated Main workspace");
    expect(drawer).not.toContain("data-effective-workspace-root");
  });
});
