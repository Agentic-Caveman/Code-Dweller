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
  test("task board and the viewport can be docked at the same time", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("viewport", "docked");
      useSessionUiStore.getState().setPanelMode("taskBoard", "docked");

      const state = useSessionUiStore.getState();
      expect(state.panels.viewport.mode).toBe("docked");
      expect(state.panels.taskBoard.mode).toBe("docked");
    });
  });

  test("closing one panel leaves the other panel open", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("viewport", "docked");
      useSessionUiStore.getState().setPanelMode("taskBoard", "docked");
      useSessionUiStore.getState().setPanelMode("taskBoard", "closed");

      const state = useSessionUiStore.getState();
      expect(state.panels.taskBoard.mode).toBe("closed");
      expect(state.panels.viewport.mode).toBe("docked");
    });
  });

  test("most recently opened panel takes the rightmost dock slot", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("viewport", "docked");
      useSessionUiStore.getState().setPanelMode("taskBoard", "docked");

      // dockOrder is chronological; PanelDockLayer renders it reversed so the
      // most recent open (taskBoard) gets rightOffset 0 (the right edge) and
      // the viewport shifts left by taskBoard's width.
      expect(useSessionUiStore.getState().dockOrder).toEqual(["viewport", "taskBoard"]);
    });
  });

  test("re-opening an already docked panel keeps its dock slot stable", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("viewport", "docked");
      useSessionUiStore.getState().setPanelMode("taskBoard", "docked");
      useSessionUiStore.getState().setPanelMode("viewport", "docked");

      expect(useSessionUiStore.getState().dockOrder).toEqual(["viewport", "taskBoard"]);
    });
  });

  test("closing or detaching removes a panel from the dock order", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("viewport", "docked");
      useSessionUiStore.getState().setPanelMode("taskBoard", "docked");
      useSessionUiStore.getState().setPanelMode("viewport", "closed");

      expect(useSessionUiStore.getState().dockOrder).toEqual(["taskBoard"]);

      useSessionUiStore.getState().setPanelMode("taskBoard", "detached");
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

  test("viewport and task board both participate in dock order independently", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("viewport", "docked");
      useSessionUiStore.getState().setPanelMode("taskBoard", "docked");

      expect(useSessionUiStore.getState().dockOrder).toEqual(["viewport", "taskBoard"]);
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
      useSessionUiStore.getState().setPanelMode("taskBoard", "docked");
      useSessionUiStore.getState().setPanelMode("viewport", "docked");

      const state = useSessionUiStore.getState();
      expect(state.panels.taskBoard.mode).toBe("docked");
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

  test("mode switches open the unified viewport plus the mode's side panel", () => {
    expect(appSource).toContain('void openPanelDocked("viewport");');
    expect(appSource).toContain('void openPanelDocked("projectRoot");');
    const modeEffect = appSource.match(/Mode changes open[\s\S]*?\[agentViewportOpenByDefault, interactionMode\]\);/)?.[0] ?? "";
    // Agentic Caveman opens Task Board first so the viewport (the wider
    // panel) lands in the rightmost slot with the board to its left.
    expect(modeEffect).toContain('if (interactionMode === "agentic")');
    expect(modeEffect).toContain('void openPanelDocked("taskBoard");');
    expect(modeEffect.indexOf('void openPanelDocked("taskBoard");')).toBeLessThan(
      modeEffect.indexOf('void openPanelDocked("viewport");'),
    );
    // Code Dweller opens the viewport + Project Root. The built-in console
    // stays opt-in through the tools rail; mode entry never auto-opens or
    // auto-starts it.
    expect(modeEffect).toContain('if (interactionMode === "code")');
    expect(modeEffect).toContain('void openPanelDocked("projectRoot");');
    expect(modeEffect).not.toContain('openPanelDocked("console")');
    expect(modeEffect).not.toContain("startConsole");
    // Caveman opens nothing; viewport replacement is centralized in panel state/controller.
    expect(modeEffect).not.toContain("caveman");
    expect(modeEffect).not.toContain("closePanel");
  });

  test("project root panel renders from panel state with a close affordance", () => {
    expect(appSource).toContain("{projectRootOpen && <CodeFilesDrawer />}");
    expect(appSource).toContain('state.panels.projectRoot.mode === "docked"');
    expect(appSource).toContain('data-panel-close="projectRoot"');
    expect(appSource).toContain('void closePanel("projectRoot")');
    expect(appSource).not.toContain('{interactionMode === "code" && <CodeFilesDrawer />}');
  });

  test("project root panel header and empty state use user-facing language", () => {
    const drawer = appSource.match(/function CodeFilesDrawer\(\) \{[\s\S]*?\n\}\n\nfunction /)?.[0] ?? "";
    expect(drawer).toContain(">\n          Project Root\n        </span>");
    expect(drawer).toContain("Select a project root folder to begin.");
    // The composer chip may keep its "select root" label, but the panel header
    // and empty state must not surface raw technical copy.
    expect(drawer).not.toContain("No workspace files loaded");
    expect(drawer).not.toContain("TOOL_FAILED");
  });

  test("Project Root clears the session status while temporary drawers keep the rail grid", () => {
    // Project Root sits lower than the temporary left-rail drawers so its
    // chrome never crosses the session status strip at the top of the app.
    const projectRoot = appSource.match(/data-panel-id="projectRoot"[\s\S]*?className="([^"]*)"/)?.[1] ?? "";
    expect(projectRoot).toContain("left-[60px]");
    expect(projectRoot).toContain("top-10");

    const sessions = appSource.match(/data-session-sidebar="chat"[\s\S]*?className="([^"]*)"/)?.[1] ?? "";
    expect(sessions).toContain("left-[60px]");
    expect(sessions).toContain("top-4");
    expect(sessions).toContain("z-40");

    const toolsDrawer = appSource.match(/function ToolsDrawer\(\{[\s\S]*?className="(absolute left-\[[^"]*)"/)?.[1] ?? "";
    expect(toolsDrawer).toContain("left-[60px]");
    expect(toolsDrawer).toContain("top-4");
    expect(toolsDrawer).toContain("z-40");

    // The temporary panels no longer carry the old 16px offset (left-[76px]),
    // and Project Root keeps its left-rail anchor rather than sliding right.
    expect(toolsDrawer).not.toContain("left-[76px]");
    expect(sessions).not.toContain("left-[76px]");
    expect(projectRoot).not.toContain("left-[76px]");
  });

  test("the docked panel layer renders from dock order, right edge first", () => {
    const layer = appSource.match(/function PanelDockLayer\(\) \{[\s\S]*?\n\}/)?.[0] ?? "";
    expect(layer).toContain("state.dockOrder");
    expect(layer).toContain(".reverse()");
    expect(layer).toContain('panelId !== "projectRoot"');
    expect(layer).toContain("panelDockWidth(panelId)");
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
    const chip = appSource.match(/function WorkspaceRootChip\(\{ root \}[\s\S]*?\n\}/)?.[0] ?? "";
    expect(chip).toContain("pickWorkspaceRoot");
    expect(chip).toContain("onClick");
  });
});


describe("detached panel dock routing", () => {
  test("dock requests broadcast to the main listener instead of targeting a magic label", () => {
    const source = readFileSync(new URL("../src/panels/panelController.ts", import.meta.url), "utf8");

    expect(source).toContain('import { listen, emit, type UnlistenFn } from "@tauri-apps/api/event";');
    expect(source).toContain("await emit(PANEL_DOCK_REQUESTED_EVENT, { panelId });");
    expect(source).toContain("await getCurrentWebviewWindow().close();");
    expect(source).toContain('console.warn("[panel] dock request emit failed"');
    expect(source).not.toContain('emitTo("main"');
  });
});
