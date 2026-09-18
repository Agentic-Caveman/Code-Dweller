import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { useSessionUiStore } from "../src/stores/sessionUiStore";
import { DEFAULT_VIEWPORT_DOCKED_WIDTH, PANEL_CONFIG, PANEL_IDS } from "../src/panels/types";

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
      useSessionUiStore.getState().setPanelBoundsForSession("session-a", "viewport", {
        x: 10,
        y: 20,
        width: 700,
        height: 500,
      }, true);
      useSessionUiStore.getState().setActiveSessionId("session-b");
      expect(useSessionUiStore.getState().panels.viewport.bounds.width).toBe(PANEL_CONFIG.viewport.defaultBounds.width);
      useSessionUiStore.getState().setActiveSessionId("session-a");
      expect(useSessionUiStore.getState().panels.viewport.bounds.width).toBe(700);
    });
  });

  test("agent runs and the viewport can be docked at the same time", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("viewport", "docked");
      useSessionUiStore.getState().setPanelMode("agents", "docked");

      const state = useSessionUiStore.getState();
      expect(state.panels.viewport.mode).toBe("docked");
      expect(state.panels.agents.mode).toBe("docked");
    });
  });

  test("closing one panel leaves the other panel open", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("viewport", "docked");
      useSessionUiStore.getState().setPanelMode("agents", "docked");
      useSessionUiStore.getState().setPanelMode("agents", "closed");

      const state = useSessionUiStore.getState();
      expect(state.panels.agents.mode).toBe("closed");
      expect(state.panels.viewport.mode).toBe("docked");
    });
  });

  test("most recently opened panel takes the rightmost dock slot", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("viewport", "docked");
      useSessionUiStore.getState().setPanelMode("agents", "docked");

      // dockOrder is chronological; PanelDockLayer renders it reversed so the
      // most recent open (agents) gets rightOffset 0 (the right edge) and
      // the viewport shifts left by agents's width.
      expect(useSessionUiStore.getState().dockOrder).toEqual(["viewport", "agents"]);
    });
  });

  test("re-opening an already docked panel keeps its dock slot stable", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("viewport", "docked");
      useSessionUiStore.getState().setPanelMode("agents", "docked");
      useSessionUiStore.getState().setPanelMode("viewport", "docked");

      expect(useSessionUiStore.getState().dockOrder).toEqual(["viewport", "agents"]);
    });
  });

  test("closing or detaching removes a panel from the dock order", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("viewport", "docked");
      useSessionUiStore.getState().setPanelMode("agents", "docked");
      useSessionUiStore.getState().setPanelMode("viewport", "closed");

      expect(useSessionUiStore.getState().dockOrder).toEqual(["agents"]);

      useSessionUiStore.getState().setPanelMode("agents", "detached");
      expect(useSessionUiStore.getState().dockOrder).toEqual([]);
    });
  });

  test("project root is a real panel with independent open/closed state", () => {
    expect(PANEL_IDS).toContain("projectRoot");
    expect(PANEL_CONFIG.projectRoot.chromeTitle).toBe("Project Root");

    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("projectRoot", "docked");
      useSessionUiStore.getState().setPanelMode("viewport", "docked");
      useSessionUiStore.getState().setPanelMode("viewport", "closed");

      expect(useSessionUiStore.getState().panels.projectRoot.mode).toBe("docked");
    });
  });

  test("viewport and agent runs both participate in dock order independently", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("viewport", "docked");
      useSessionUiStore.getState().setPanelMode("agents", "docked");

      expect(useSessionUiStore.getState().dockOrder).toEqual(["viewport", "agents"]);
      expect(useSessionUiStore.getState().panels.viewport.mode).toBe("docked");
    });
  });
});

describe("viewport identity", () => {
  test("there is a single unified viewport identity; the old dual identities are gone", () => {
    expect(PANEL_IDS).toContain("viewport");
    expect(PANEL_IDS).not.toContain("agentViewport");
    expect(PANEL_IDS).not.toContain("codeViewport");
    expect(PANEL_CONFIG.viewport.chromeTitle).toBe("Viewport");
  });

  test("opening the viewport does not close any other panel", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("agents", "docked");
      useSessionUiStore.getState().setPanelMode("viewport", "docked");

      const state = useSessionUiStore.getState();
      expect(state.panels.agents.mode).toBe("docked");
      expect(state.panels.viewport.mode).toBe("docked");
    });
  });

  test("AgentViewportPanel accepts only the unified viewport panel id", () => {
    const panelSource = readFileSync(
      new URL("../src/components/AgentViewportPanel.tsx", import.meta.url),
      "utf8",
    ).replace(/\r\n/g, "\n");
    expect(panelSource).toContain('panelId: "viewport";');
    expect(panelSource).not.toContain('"agentViewport" | "codeViewport"');
  });

  test("the viewport stores a clamped docked width", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelWidth("viewport", 620);
      expect(useSessionUiStore.getState().panels.viewport.bounds.width).toBe(620);

      useSessionUiStore.getState().setPanelWidth("viewport", 1);
      expect(useSessionUiStore.getState().panels.viewport.bounds.width).toBe(PANEL_CONFIG.viewport.minWidth);

      useSessionUiStore.getState().setPanelWidth("viewport", 10_000);
      expect(useSessionUiStore.getState().panels.viewport.bounds.width).toBe(640);
    });
  });

  test("the viewport defaults to the shared viewport width", () => {
    withCleanStore(() => {
      expect(useSessionUiStore.getState().panelDockWidth("viewport")).toBe(DEFAULT_VIEWPORT_DOCKED_WIDTH);
    });
  });

  test("the viewport uses its stored width once persisted", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelWidth("viewport", 620);
      expect(useSessionUiStore.getState().panelDockWidth("viewport")).toBe(620);
    });
  });
});

describe("panel control wiring", () => {
  test("the solo-dock helper is gone; tools menu items use shared panel toggling", () => {
    expect(appSource).not.toContain("openSoloDockedPanel");
    expect(appSource).toContain("async function togglePanelDocked");
    expect(appSource).toContain("void togglePanelDocked(action)");
  });

  test("Tools opens the viewport explicitly and mode-independently", () => {
    // The Tools handler routes to the panel named by the action; it never reads
    // interactionMode to decide which viewport to open.
    const handler = appSource.match(/const handleToolAction = \(action: ToolsDrawerAction\) => \{[\s\S]*?\n  \};/)?.[0] ?? "";
    expect(handler).toContain("void togglePanelDocked(action)");
    expect(handler).not.toContain("interactionMode");
  });

  test("mode switches do not auto-open panels", () => {
    // Panels are session-owned view state. Mode changes only update chat
    // metadata; explicit Tools actions and plan acceptance open destinations.
    expect(appSource).not.toContain("Mode changes open");
    expect(appSource).not.toContain("agentViewportOpenByDefault");
    expect(appSource).not.toContain('void openPanelDocked("agents");');
    expect(appSource).not.toContain('void openPanelDocked("projectRoot");');
  });

  test("project root opens as a workspace tile with a close affordance", () => {
    // Project Root is a surface in the session's grid, not an aside the shell
    // draws from a panel mode. Its close button closes that tile.
    expect(appSource).toContain('{surface.kind === "projectRoot" && (');
    expect(appSource).toContain("<CodeFilesDrawer onClose={() => closeWorkstationView(surface)} />");
    expect(appSource).toContain('data-panel-close="projectRoot"');
    expect(appSource).not.toContain("{projectRootOpen && <CodeFilesDrawer />}");
    expect(appSource).not.toContain('{interactionMode === "code" && <CodeFilesDrawer />}');
  });

  test("project root panel header and empty state use user-facing language", () => {
    const drawer = appSource.match(/function CodeFilesDrawer\([\s\S]*?\n\}\n\nfunction /)?.[0] ?? "";
    expect(drawer).toContain(">\n          Project Root\n        </span>");
    expect(drawer).toContain("Select a project root folder to begin.");
    // The composer chip may keep its "select root" label, but the panel header
    // and empty state must not surface raw technical copy.
    expect(drawer).not.toContain("No workspace files loaded");
    expect(drawer).not.toContain("TOOL_FAILED");
  });

  test("Project Root carries no geometry of its own while temporary drawers keep the rail grid", () => {
    // Project Root is a tile now: the grid places and sizes it, so the drawer
    // fills its host instead of anchoring itself to the left rail. The
    // temporary drawers are still asides and still keep the rail grid.
    const projectRoot = appSource.match(/data-panel-id="projectRoot"[\s\S]*?className="([^"]*)"/)?.[1] ?? "";
    expect(projectRoot).toContain("h-full");
    expect(projectRoot).toContain("w-full");
    expect(projectRoot).not.toContain("absolute");
    expect(projectRoot).not.toContain("left-[60px]");

    const sessions = appSource.match(/data-session-sidebar="chat"[\s\S]*?className="([^"]*)"/)?.[1] ?? "";
    expect(sessions).toContain("left-[60px]");
    expect(sessions).toContain("top-4");
    expect(sessions).toContain("z-40");

    const toolsDrawer = appSource.match(/function ToolsDrawer\(\{[\s\S]*?className="(absolute left-\[[^"]*)"/)?.[1] ?? "";
    expect(toolsDrawer).toContain("left-[60px]");
    expect(toolsDrawer).toContain("top-4");
    expect(toolsDrawer).toContain("z-40");

    // The temporary panels no longer carry the old 16px offset (left-[76px]).
    expect(toolsDrawer).not.toContain("left-[76px]");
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

  test("the viewport resize uses an invisible left-border hit zone", () => {
    const chrome = appSource.match(/function PanelChrome\([\s\S]*?\n\}\n\nfunction CodeFilesDrawer/)?.[0] ?? "";

    expect(chrome).toContain('panelId === "viewport"');
    expect(chrome).toContain("onPointerDown={startPanelResize}");
    expect(chrome).toContain('data-panel-resize-edge="left"');
    expect(chrome).toContain("cursor-ew-resize");
    expect(chrome).toContain("aria-hidden");
    expect(chrome).not.toContain("Grip");
    expect(chrome).not.toContain("resize handle");
  });

  test("composer workspace root chip launches the folder picker", () => {
    const chip = appSource.match(/function WorkspaceRootChip\(\{ root[^}]*\}[\s\S]*?\n\}/)?.[0] ?? "";
    expect(chip).toContain("pickWorkspaceRoot");
    expect(chip).toContain("onClick");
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
    expect(source).toContain("await emit(PANEL_DOCK_REQUESTED_EVENT, { panelId, sessionId: ownerSessionId });");
    expect(source).toContain("await getCurrentWebviewWindow().close();");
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
