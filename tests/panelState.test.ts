import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { useSessionUiStore } from "../src/stores/sessionUiStore";
import { PANEL_CONFIG, PANEL_IDS } from "../src/panels/types";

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

  test("both viewport identities and the docked stack participate in dock order", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("agentViewport", "docked");
      useSessionUiStore.getState().setPanelMode("codeViewport", "docked");
      useSessionUiStore.getState().setPanelMode("taskBoard", "docked");

      expect(useSessionUiStore.getState().dockOrder).toEqual([
        "agentViewport",
        "codeViewport",
        "taskBoard",
      ]);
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

  test("panel state can persist both viewport identities at once", () => {
    withCleanStore(() => {
      const initial = useSessionUiStore.getState().panels;
      expect(initial.agentViewport).toBeDefined();
      expect(initial.codeViewport).toBeDefined();

      useSessionUiStore.getState().setPanelMode("agentViewport", "docked");
      useSessionUiStore.getState().setPanelMode("codeViewport", "docked");

      const state = useSessionUiStore.getState();
      expect(state.panels.agentViewport.mode).toBe("docked");
      expect(state.panels.codeViewport.mode).toBe("docked");
    });
  });

  test("opening one viewport never mutates the other viewport", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("codeViewport", "docked");
      const codeBefore = useSessionUiStore.getState().panels.codeViewport;

      // Opening the Agentic Viewport must leave the already-open Code Viewport
      // exactly as it was — no transform into the other identity, no close.
      useSessionUiStore.getState().setPanelMode("agentViewport", "docked");
      expect(useSessionUiStore.getState().panels.codeViewport).toEqual(codeBefore);

      const agentBefore = useSessionUiStore.getState().panels.agentViewport;
      useSessionUiStore.getState().setPanelMode("agentViewport", "closed");
      expect(useSessionUiStore.getState().panels.codeViewport).toEqual(codeBefore);
      expect(useSessionUiStore.getState().panels.agentViewport).not.toEqual(agentBefore);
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

      useSessionUiStore.getState().setPanelWidth("codeViewport", 760);
      expect(useSessionUiStore.getState().panels.codeViewport.bounds.width).toBe(760);
      expect(useSessionUiStore.getState().panels.agentViewport).toEqual(agentBefore);

      useSessionUiStore.getState().setPanelWidth("codeViewport", 1);
      expect(useSessionUiStore.getState().panels.codeViewport.bounds.width).toBe(PANEL_CONFIG.codeViewport.minWidth);

      useSessionUiStore.getState().setPanelWidth("codeViewport", 10_000);
      expect(useSessionUiStore.getState().panels.codeViewport.bounds.width).toBe(860);
    });
  });

  test("Code Viewport uses stored width while Agentic Viewport keeps configured width", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelWidth("codeViewport", 720);

      expect(useSessionUiStore.getState().panelDockWidth("codeViewport")).toBe(720);
      expect(useSessionUiStore.getState().panelDockWidth("agentViewport")).toBe(PANEL_CONFIG.agentViewport.width);
    });
  });
});

describe("panel control wiring", () => {
  test("the solo-dock helper is gone; tools menu items toggle only their own panel", () => {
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

  test("mode switches open the correct viewport, never close or transform the other", () => {
    expect(appSource).toContain('void openPanelDocked("agentViewport");');
    expect(appSource).toContain('void openPanelDocked("codeViewport");');
    expect(appSource).toContain('void openPanelDocked("projectRoot");');
    const modeEffect = appSource.match(/Mode changes only ever OPEN[\s\S]*?\[agentViewportOpenByDefault, interactionMode\]\);/)?.[0] ?? "";
    // Agentic Caveman opens Agentic Viewport + Task Board.
    expect(modeEffect).toContain('if (interactionMode === "agentic")');
    expect(modeEffect).toContain('void openPanelDocked("agentViewport");');
    expect(modeEffect).toContain('void openPanelDocked("taskBoard");');
    // Code Dweller opens Code Viewport + Project Root.
    expect(modeEffect).toContain('if (interactionMode === "code")');
    expect(modeEffect).toContain('void openPanelDocked("codeViewport");');
    expect(modeEffect).toContain('void openPanelDocked("projectRoot");');
    // Caveman opens nothing; nothing ever closes or transforms a viewport here.
    expect(modeEffect).not.toContain("caveman");
    expect(modeEffect).not.toContain("closePanel");
  });

  test("switching to Agentic Caveman leaves an open Code Viewport untouched", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("codeViewport", "docked");
      const codeBefore = useSessionUiStore.getState().panels.codeViewport;

      // Replays the agentic mode side effect (open-only).
      useSessionUiStore.getState().setPanelMode("agentViewport", "docked");
      useSessionUiStore.getState().setPanelMode("taskBoard", "docked");

      const state = useSessionUiStore.getState();
      expect(state.panels.codeViewport).toEqual(codeBefore);
      expect(state.panels.agentViewport.mode).toBe("docked");
      expect(state.panels.taskBoard.mode).toBe("docked");
    });
  });

  test("switching to Code Dweller leaves an open Agentic Viewport untouched", () => {
    withCleanStore(() => {
      useSessionUiStore.getState().setPanelMode("agentViewport", "docked");
      const agentBefore = useSessionUiStore.getState().panels.agentViewport;

      // Replays the code mode side effect (open-only).
      useSessionUiStore.getState().setPanelMode("codeViewport", "docked");
      useSessionUiStore.getState().setPanelMode("projectRoot", "docked");

      const state = useSessionUiStore.getState();
      expect(state.panels.agentViewport).toEqual(agentBefore);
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

  test("Tools and Chat Sessions share Project Root's top/left alignment grid", () => {
    // Project Root anchors the left rail at left-[60px] top-4; the temporary
    // Tools and Chat Sessions drawers must match that top/left contract and
    // render on top (z-40) rather than shoving Project Root to the right.
    const projectRoot = appSource.match(/data-panel-id="projectRoot"[\s\S]*?className="([^"]*)"/)?.[1] ?? "";
    expect(projectRoot).toContain("left-[60px]");
    expect(projectRoot).toContain("top-4");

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
