import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { useSessionUiStore } from "../src/stores/sessionUiStore";
import { DEFAULT_CODE_DOCKED_WIDTH, PANEL_CONFIG, PANEL_IDS } from "../src/panels/types";

const appSource = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8").replace(/\r\n/g, "\n");

function withCleanStore(run: () => void) {
  const before = useSessionUiStore.getState();
  try {
    run();
  } finally {
    useSessionUiStore.setState(before, true);
  }
}

describe("independent panel states", () => {
  test("detached panel bounds remain owned by their session", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setActiveSessionId("session-a");
      useSessionUiStore.getState().setPanelBoundsForSession("session-a", "files", {
        x: 10,
        y: 20,
        width: 700,
        height: 500,
      }, true);
      useSessionUiStore.getState().setActiveSessionId("session-b");
      expect(useSessionUiStore.getState().panels.files.bounds.width).toBe(PANEL_CONFIG.files.defaultBounds.width);
      useSessionUiStore.getState().setActiveSessionId("session-a");
      expect(useSessionUiStore.getState().panels.files.bounds.width).toBe(700);
    });
  });

  test("agent runs and the Code panel can be docked at the same time", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("files", "docked");
      useSessionUiStore.getState().setPanelMode("agents", "docked");

      const state = useSessionUiStore.getState();
      expect(state.panels.files.mode).toBe("docked");
      expect(state.panels.agents.mode).toBe("docked");
    });
  });

  test("closing one panel leaves the other panel open", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("files", "docked");
      useSessionUiStore.getState().setPanelMode("agents", "docked");
      useSessionUiStore.getState().setPanelMode("agents", "closed");

      const state = useSessionUiStore.getState();
      expect(state.panels.agents.mode).toBe("closed");
      expect(state.panels.files.mode).toBe("docked");
    });
  });

  test("most recently opened panel takes the rightmost dock slot", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("files", "docked");
      useSessionUiStore.getState().setPanelMode("agents", "docked");

      // dockOrder is chronological; PanelDockLayer renders it reversed so the
      // most recent open (agents) gets rightOffset 0 (the right edge) and
      // the Code panel shifts left by agents's width.
      expect(useSessionUiStore.getState().dockOrder).toEqual(["files", "agents"]);
    });
  });

  test("re-opening an already docked panel keeps its dock slot stable", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("files", "docked");
      useSessionUiStore.getState().setPanelMode("agents", "docked");
      useSessionUiStore.getState().setPanelMode("files", "docked");

      expect(useSessionUiStore.getState().dockOrder).toEqual(["files", "agents"]);
    });
  });

  test("closing or detaching removes a panel from the dock order", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("files", "docked");
      useSessionUiStore.getState().setPanelMode("agents", "docked");
      useSessionUiStore.getState().setPanelMode("files", "closed");

      expect(useSessionUiStore.getState().dockOrder).toEqual(["agents"]);

      useSessionUiStore.getState().setPanelMode("agents", "detached");
      expect(useSessionUiStore.getState().dockOrder).toEqual([]);
    });
  });

  test("project root is a real panel with independent open/closed state", () => {
    expect(PANEL_IDS).toContain("projectRoot");
    expect(PANEL_CONFIG.projectRoot.chromeTitle).toBe("Project Folder");

    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("projectRoot", "docked");
      useSessionUiStore.getState().setPanelMode("files", "docked");
      useSessionUiStore.getState().setPanelMode("files", "closed");

      expect(useSessionUiStore.getState().panels.projectRoot.mode).toBe("docked");
    });
  });

  test("Code and agent runs both participate in dock order independently", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("files", "docked");
      useSessionUiStore.getState().setPanelMode("agents", "docked");

      expect(useSessionUiStore.getState().dockOrder).toEqual(["files", "agents"]);
      expect(useSessionUiStore.getState().panels.files.mode).toBe("docked");
    });
  });
});

describe("code surface identity", () => {
  test("Code and Live Diff are first-class panels; the old viewport identities are gone", () => {
    expect(PANEL_IDS).toContain("files");
    expect(PANEL_IDS).toContain("diff");
    expect(PANEL_IDS).not.toContain("viewport");
    expect(PANEL_IDS).not.toContain("agentViewport");
    expect(PANEL_IDS).not.toContain("codeViewport");
    expect(PANEL_CONFIG.files.chromeTitle).toBe("Code");
    expect(PANEL_CONFIG.diff.chromeTitle).toBe("Live Diff");
  });

  test("opening the Code panel does not close any other panel", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("agents", "docked");
      useSessionUiStore.getState().setPanelMode("files", "docked");

      const state = useSessionUiStore.getState();
      expect(state.panels.agents.mode).toBe("docked");
      expect(state.panels.files.mode).toBe("docked");
    });
  });

  test("the retired viewport is absent from production panel routing", () => {
    expect(appSource).not.toContain("AgentViewportPanel");
    expect(appSource).not.toContain('panelId === "viewport"');
  });

  test("the Code panel stores a clamped docked width", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelWidth("files", 620);
      expect(useSessionUiStore.getState().panels.files.bounds.width).toBe(620);

      useSessionUiStore.getState().setPanelWidth("files", 1);
      expect(useSessionUiStore.getState().panels.files.bounds.width).toBe(PANEL_CONFIG.files.minWidth);

      useSessionUiStore.getState().setPanelWidth("files", 10_000);
      expect(useSessionUiStore.getState().panels.files.bounds.width).toBe(640);
    });
  });

  test("the Code panel defaults to the shared code width", () => {
    withCleanStore(() => {
      expect(useSessionUiStore.getState().panelDockWidth("files")).toBe(DEFAULT_CODE_DOCKED_WIDTH);
    });
  });

  test("the Code panel uses its stored width once persisted", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelWidth("files", 620);
      expect(useSessionUiStore.getState().panelDockWidth("files")).toBe(620);
    });
  });
});

describe("panel control wiring", () => {
  test("the solo-dock helper is gone; workstation menu items use shared panel toggling", () => {
    expect(appSource).not.toContain("openSoloDockedPanel");
    expect(appSource).toContain("async function togglePanelDocked");
    expect(appSource).toContain("void togglePanelDocked(action)");
  });

  test("the Tools rail item and drawer are gone", () => {
    expect(appSource).not.toContain('id: "tools", icon:');
    expect(appSource).not.toContain("function ToolsDrawer(");
  });

  test("mode switches do not auto-open panels", () => {
    // Panels are session-owned view state. Mode changes only update chat
    // metadata; explicit workstation actions and plan acceptance open destinations.
    expect(appSource).not.toContain("Mode changes open");
    expect(appSource).not.toContain("agentViewportOpenByDefault");
    expect(appSource).not.toContain('void openPanelDocked("agents");');
    expect(appSource).not.toContain('void openPanelDocked("projectRoot");');
  });

  test("project root uses the workspace tab as its only title and close chrome", () => {
    // Project Root is a surface in the session's grid, not an aside the shell
    // draws from a panel mode. The outer workspace tab already names and closes
    // the tile, so the drawer must not duplicate either control internally.
    expect(appSource).toContain('{surface.kind === "projectRoot" && (');
    expect(appSource).toContain("<CodeFilesDrawer />");
    expect(appSource).not.toContain('data-panel-close="projectRoot"');
    expect(appSource).not.toContain('title="Close Project Root"');
    expect(appSource).not.toContain("{projectRootOpen && <CodeFilesDrawer />}");
    expect(appSource).not.toContain('{interactionMode === "code" && <CodeFilesDrawer />}');
  });

  test("project root omits redundant internal title chrome and keeps a user-facing empty state", () => {
    const drawer = appSource.match(/function CodeFilesDrawer\([\s\S]*?\n\}\n\nfunction /)?.[0] ?? "";
    expect(drawer).not.toContain(">\n          Project Root\n        </span>");
    expect(drawer).toContain("Select a project folder to begin.");
    // The composer chip may keep its "select root" label, but the empty state
    // must not surface raw technical copy.
    expect(drawer).not.toContain("No workspace files loaded");
    expect(drawer).not.toContain("TOOL_FAILED");
  });

  test("Project Root carries no geometry of its own while the Sessions drawer keeps the rail grid", () => {
    // Project Root is a tile now: the grid places and sizes it, so the drawer
    // fills its host instead of anchoring itself to the left rail. The
    // temporary drawers are still asides and still keep the rail grid.
    const projectRoot = appSource.match(/data-panel-id="projectRoot"[\s\S]*?className="([^"]*)"/)?.[1] ?? "";
    expect(projectRoot).toContain("h-full");
    expect(projectRoot).toContain("w-full");
    expect(projectRoot).not.toContain("absolute");
    expect(projectRoot).not.toContain("left-[60px]");

    const sessions = appSource.match(/data-session-sidebar="chat"[\s\S]*?className="([^"]*)"/)?.[1] ?? "";
    expect(sessions).toContain("left-[var(--app-nav-width)]");
    expect(sessions).toContain("top-0");
    expect(sessions).toContain("z-[110]");

    // The temporary panels no longer carry the old 16px offset (left-[76px]).
    expect(sessions).not.toContain("left-[76px]");
  });

  test("the dock layer draws nothing and only migrates layouts off the old asides", () => {
    // Panels are workspace surfaces now, so there is no dock to draw. What is
    // left converts sessions saved while they were still floating: a stale
    // `mode: "docked"` is re-opened through `openPanelDocked`, which routes it
    // into the split tree and clears the mode.
    const layer = appSource.match(/function PanelDockLayer\(\) \{[\s\S]*?\n\}/)?.[0] ?? "";
    expect(layer).toContain('panels[panelId].mode === "docked" && isWorkspaceHostedPanel(panelId)');
    expect(layer).toContain("void openPanelDocked(panelId, activeSessionId)");
    expect(layer).toContain("return null;");
    expect(layer).not.toContain("state.dockOrder");
    expect(layer).not.toContain("panelDockWidth(panelId)");
  });

  test("the Code panel resize uses an invisible left-border hit zone", () => {
    const chrome = appSource.match(/function PanelChrome\([\s\S]*?\n\}\n\nfunction CodeFilesDrawer/)?.[0] ?? "";

    expect(chrome).toContain('panelId === "files"');
    expect(chrome).toContain("onPointerDown={startPanelResize}");
    expect(chrome).toContain('data-panel-resize-edge="left"');
    expect(chrome).toContain("cursor-ew-resize");
    expect(chrome).toContain("aria-hidden");
    expect(chrome).not.toContain("Grip");
    expect(chrome).not.toContain("resize handle");
  });

  test("composer workspace root chip launches the folder picker", () => {
    const start = appSource.indexOf("function WorkspaceSetupControls");
    const end = appSource.indexOf("// \"Restore workspace to before this turn\"", start);
    const controls = appSource.slice(start, end);
    expect(controls).toContain("pickWorkspaceRoot");
    expect(controls).toContain("handleRootClick");
    expect(controls).toContain("onClick={handleRootClick}");
  });
});


describe("leaving chat", () => {
  /**
   * Detached panels are their own windows. Closing them on a view change also
   * persisted their mode as "closed", and restoreDetachedPanels only reopens
   * what is persisted as "detached" — so visiting Settings permanently
   * un-detached the displayed session's windows, while another session's
   * identical windows survived because the loop only reached one session.
   */
  test("closes docked panels and leaves detached windows alone", () => {
    const guard = appSource.slice(
      appSource.indexOf("Docked panels live inside the chat layout"),
      appSource.indexOf("restoreDetachedPanels(activeSessionId)"),
    );

    expect(guard).toContain('if (panels[panelId]?.mode !== "docked") continue;');
    expect(guard).toContain("void closePanel(panelId, activeSessionId)");
    // The mode is read before anything is closed, so a detached window is never
    // reached by the loop at all.
    expect(guard.indexOf("useSessionUiStore.getState().panels")).toBeLessThan(
      guard.indexOf("closePanel(panelId, activeSessionId)"),
    );
    expect(guard).toContain("Detached means detached.");
  });
});

describe("detached panel dock routing", () => {
  test("dock requests broadcast to the main listener instead of targeting a magic label", () => {
    const source = readFileSync(new URL("../src/panels/panelController.ts", import.meta.url), "utf8");

    expect(source).toContain('import { listen, emit, type UnlistenFn } from "@tauri-apps/api/event";');
    expect(source).toContain("await emit(PANEL_DOCK_REQUESTED_EVENT, {");
    expect(source).toContain("panelId, parentSessionId, requestId,");
    expect(source).toContain("await result;");
    expect(source).toContain("event.payload.parentSessionId?.trim()");
    expect(source).not.toContain("await getCurrentWebviewWindow().close();");
    expect(source).toContain("The main window closes us only after it has inserted the panel");
    expect(source).toContain('console.warn("[panel] dock request emit failed"');
    expect(source).not.toContain('emitTo("main"');
    expect(source).toContain(".setPanelModeForSession(sessionId, panelId");
    expect(source).toContain(".setPanelAlwaysOnTopForSession(sessionId, panelId");
    expect(source).toContain("function panelStateKey(sessionId: string)");
    expect(source).toContain("export async function restoreDetachedPanels(sessionId: string)");
    expect(appSource).toContain("if (!sessionId) return null;");
    expect(appSource).toContain("restoreDetachedPanels(activeSessionId)");
  });

});
