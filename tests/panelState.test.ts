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
  test("task board and viewport can be docked at the same time", () => {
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
      // viewport shifts left by taskBoard's width.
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
});

describe("panel control wiring", () => {
  test("the solo-dock helper is gone; tools menu items toggle only their own panel", () => {
    expect(appSource).not.toContain("openSoloDockedPanel");
    expect(appSource).toContain("async function togglePanelDocked");
    expect(appSource).toContain("void togglePanelDocked(action)");
  });

  test("mode switches only open panels and never close already-open ones", () => {
    expect(appSource).toContain('void openPanelDocked("viewport");');
    expect(appSource).toContain('void openPanelDocked("projectRoot");');
    expect(appSource).toContain('if (interactionMode === "agentic") void openPanelDocked("taskBoard");');
    const modeEffect = appSource.match(/Mode changes only ever OPEN[\s\S]*?\[interactionMode\]\);/)?.[0] ?? "";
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

  test("the docked panel layer renders from dock order, right edge first", () => {
    const layer = appSource.match(/function PanelDockLayer\(\) \{[\s\S]*?\n\}/)?.[0] ?? "";
    expect(layer).toContain("state.dockOrder");
    expect(layer).toContain(".reverse()");
    expect(layer).toContain('panelId !== "projectRoot"');
  });

  test("composer workspace root chip launches the folder picker", () => {
    const chip = appSource.match(/function WorkspaceRootChip\(\{ root \}[\s\S]*?\n\}/)?.[0] ?? "";
    expect(chip).toContain("pickWorkspaceRoot");
    expect(chip).toContain("onClick");
  });
});
