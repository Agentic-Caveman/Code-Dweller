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
  test("task board and a viewport can be docked at the same time", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("agentViewport", "docked");
      useSessionUiStore.getState().setPanelMode("taskBoard", "docked");

      const state = useSessionUiStore.getState();
      expect(state.panels.agentViewport.mode).toBe("docked");
      expect(state.panels.taskBoard.mode).toBe("docked");
    });
  });

  test("closing one panel leaves the other panel open", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("agentViewport", "docked");
      useSessionUiStore.getState().setPanelMode("taskBoard", "docked");
      useSessionUiStore.getState().setPanelMode("taskBoard", "closed");

      const state = useSessionUiStore.getState();
      expect(state.panels.taskBoard.mode).toBe("closed");
      expect(state.panels.agentViewport.mode).toBe("docked");
    });
  });

  test("most recently opened panel takes the rightmost dock slot", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("agentViewport", "docked");
      useSessionUiStore.getState().setPanelMode("taskBoard", "docked");

      // dockOrder is chronological; PanelDockLayer renders it reversed so the
      // most recent open (taskBoard) gets rightOffset 0 (the right edge) and
      // the viewport shifts left by taskBoard's width.
      expect(useSessionUiStore.getState().dockOrder).toEqual(["agentViewport", "taskBoard"]);
    });
  });

  test("re-opening an already docked panel keeps its dock slot stable", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("agentViewport", "docked");
      useSessionUiStore.getState().setPanelMode("taskBoard", "docked");
      useSessionUiStore.getState().setPanelMode("agentViewport", "docked");

      expect(useSessionUiStore.getState().dockOrder).toEqual(["agentViewport", "taskBoard"]);
    });
  });

  test("closing or detaching removes a panel from the dock order", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("agentViewport", "docked");
      useSessionUiStore.getState().setPanelMode("taskBoard", "docked");
      useSessionUiStore.getState().setPanelMode("agentViewport", "closed");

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
      useSessionUiStore.getState().setPanelMode("agentViewport", "docked");
      useSessionUiStore.getState().setPanelMode("agentViewport", "closed");

      expect(useSessionUiStore.getState().panels.projectRoot.mode).toBe("docked");
    });
  });

  test("viewport identities share one dock slot while the rest of the stack participates in dock order", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("agentViewport", "docked");
      useSessionUiStore.getState().setPanelMode("codeViewport", "docked");
      useSessionUiStore.getState().setPanelMode("taskBoard", "docked");

      expect(useSessionUiStore.getState().dockOrder).toEqual([
        "codeViewport",
        "taskBoard",
      ]);
      expect(useSessionUiStore.getState().panels.agentViewport.mode).toBe("closed");
    });
  });
});

describe("viewport identity", () => {
  test("two explicit viewport identities exist; the ambiguous single viewport is gone", () => {
    expect(PANEL_IDS).toContain("agentViewport");
    expect(PANEL_IDS).toContain("codeViewport");
    expect(PANEL_IDS).not.toContain("viewport");
    expect(PANEL_CONFIG.agentViewport.chromeTitle).toBe("Agentic Viewport");
    expect(PANEL_CONFIG.codeViewport.chromeTitle).toBe("Code Viewport");
  });

  test("panel state keeps only one viewport identity docked at once", () => {
    withCleanStore(() => {
      const initial = useSessionUiStore.getState().panels;
      expect(initial.agentViewport).toBeDefined();
      expect(initial.codeViewport).toBeDefined();

      useSessionUiStore.getState().setPanelMode("agentViewport", "docked");
      useSessionUiStore.getState().setPanelMode("codeViewport", "docked");

      const state = useSessionUiStore.getState();
      expect(state.panels.agentViewport.mode).toBe("closed");
      expect(state.panels.codeViewport.mode).toBe("docked");
    });
  });

  test("opening one viewport closes the other viewport", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("codeViewport", "docked");

      useSessionUiStore.getState().setPanelMode("agentViewport", "docked");
      expect(useSessionUiStore.getState().panels.codeViewport.mode).toBe("closed");

      useSessionUiStore.getState().setPanelMode("codeViewport", "docked");
      expect(useSessionUiStore.getState().panels.agentViewport.mode).toBe("closed");
      expect(useSessionUiStore.getState().panels.codeViewport.mode).toBe("docked");
    });
  });

  test("AgentViewportPanel renders content from its panel identity, not interaction mode", () => {
    const panelSource = readFileSync(
      new URL("../src/components/AgentViewportPanel.tsx", import.meta.url),
      "utf8",
    ).replace(/\r\n/g, "\n");
    // Identity drives the experience; the panel no longer reads interactionMode.
    expect(panelSource).toContain('const isCodeViewport = panelId === "codeViewport";');
    expect(panelSource).not.toContain("useChatHistoryStore");
    expect(panelSource).not.toContain('interactionMode) === "code"');
  });

  test("Code Viewport stores a clamped docked width without mutating Agentic Viewport", () => {
    withCleanStore(() => {
      const agentBefore = useSessionUiStore.getState().panels.agentViewport;

      useSessionUiStore.getState().setPanelWidth("codeViewport", 620);
      expect(useSessionUiStore.getState().panels.codeViewport.bounds.width).toBe(620);
      expect(useSessionUiStore.getState().panels.agentViewport).toEqual(agentBefore);

      useSessionUiStore.getState().setPanelWidth("codeViewport", 1);
      expect(useSessionUiStore.getState().panels.codeViewport.bounds.width).toBe(PANEL_CONFIG.codeViewport.minWidth);

      useSessionUiStore.getState().setPanelWidth("codeViewport", 10_000);
      expect(useSessionUiStore.getState().panels.codeViewport.bounds.width).toBe(640);
    });
  });

  test("both viewport identities default to the shared viewport width", () => {
    withCleanStore(() => {
      expect(useSessionUiStore.getState().panelDockWidth("codeViewport")).toBe(DEFAULT_VIEWPORT_DOCKED_WIDTH);
      expect(useSessionUiStore.getState().panelDockWidth("agentViewport")).toBe(DEFAULT_VIEWPORT_DOCKED_WIDTH);
    });
  });

  test("Code Viewport uses stored width while Agentic Viewport keeps its viewport default", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelWidth("codeViewport", 620);

      expect(useSessionUiStore.getState().panelDockWidth("codeViewport")).toBe(620);
      expect(useSessionUiStore.getState().panelDockWidth("agentViewport")).toBe(DEFAULT_VIEWPORT_DOCKED_WIDTH);
    });
  });
});

describe("panel control wiring", () => {
  test("the solo-dock helper is gone; tools menu items use shared panel toggling", () => {
    expect(appSource).not.toContain("openSoloDockedPanel");
    expect(appSource).toContain("async function togglePanelDocked");
    expect(appSource).toContain("void togglePanelDocked(action)");
  });

  test("Tools opens each viewport explicitly and mode-independently", () => {
    // The Tools handler routes to the panel named by the action; it never reads
    // interactionMode to decide which viewport to open.
    const handler = appSource.match(/const handleToolAction = \(action: ToolsDrawerAction\) => \{[\s\S]*?\n  \};/)?.[0] ?? "";
    expect(handler).toContain("void togglePanelDocked(action)");
    expect(handler).not.toContain("interactionMode");
  });

  test("mode switches open the correct exclusive viewport", () => {
    expect(appSource).toContain('void openPanelDocked("agentViewport");');
    expect(appSource).toContain('void openPanelDocked("codeViewport");');
    expect(appSource).toContain('void openPanelDocked("projectRoot");');
    const modeEffect = appSource.match(/Mode changes open[\s\S]*?\[agentViewportOpenByDefault, interactionMode\]\);/)?.[0] ?? "";
    expect(modeEffect).toContain("exclusive");
    // Agentic Caveman opens Agentic Viewport + Task Board.
    expect(modeEffect).toContain('if (interactionMode === "agentic")');
    expect(modeEffect).toContain('void openPanelDocked("agentViewport");');
    expect(modeEffect).toContain('void openPanelDocked("taskBoard");');
    // Code Dweller opens Code Viewport + Project Root.
    expect(modeEffect).toContain('if (interactionMode === "code")');
    expect(modeEffect).toContain('void openPanelDocked("codeViewport");');
    expect(modeEffect).toContain('void openPanelDocked("projectRoot");');
    // Caveman opens nothing; viewport replacement is centralized in panel state/controller.
    expect(modeEffect).not.toContain("caveman");
    expect(modeEffect).not.toContain("closePanel");
  });

  test("switching to Agentic Caveman replaces an open Code Viewport", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("codeViewport", "docked");

      // Replays the agentic mode side effect.
      useSessionUiStore.getState().setPanelMode("agentViewport", "docked");
      useSessionUiStore.getState().setPanelMode("taskBoard", "docked");

      const state = useSessionUiStore.getState();
      expect(state.panels.codeViewport.mode).toBe("closed");
      expect(state.panels.agentViewport.mode).toBe("docked");
      expect(state.panels.taskBoard.mode).toBe("docked");
    });
  });

  test("switching to Code Dweller replaces an open Agentic Viewport", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("agentViewport", "docked");

      // Replays the code mode side effect.
      useSessionUiStore.getState().setPanelMode("codeViewport", "docked");
      useSessionUiStore.getState().setPanelMode("projectRoot", "docked");

      const state = useSessionUiStore.getState();
      expect(state.panels.agentViewport.mode).toBe("closed");
      expect(state.panels.codeViewport.mode).toBe("docked");
      expect(state.panels.projectRoot.mode).toBe("docked");
    });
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

  test("Code Viewport resize uses an invisible left-border hit zone", () => {
    const chrome = appSource.match(/function PanelChrome\([\s\S]*?\n\}\n\nfunction CodeFilesDrawer/)?.[0] ?? "";

    expect(chrome).toContain('panelId === "codeViewport"');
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
