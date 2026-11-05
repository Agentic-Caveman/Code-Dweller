import { readFileSync } from "node:fs";
import { describe, expect, test } from "vitest";
import { PANEL_CONFIG, PANEL_IDS } from "./types";

const controller = readFileSync(new URL("./panelController.ts", import.meta.url), "utf8");
const app = readFileSync(new URL("../App.tsx", import.meta.url), "utf8");
const capability = JSON.parse(
  readFileSync(new URL("../../src-tauri/capabilities/default.json", import.meta.url), "utf8"),
) as { webviews?: string[] };

const detachedPanelCapabilityPatterns = [
  "panel-files-*",
  "panel-live-diff-*",
  "panel-browser-*",
  "panel-artifacts-*",
  "panel-agent-runs-*",
  "panel-console-*",
  "panel-project-root-*",
];

function capabilityPatternMatchesLabel(pattern: string, label: string): boolean {
  return pattern.endsWith("*") ? label.startsWith(pattern.slice(0, -1)) : label === pattern;
}

describe("detached panel docking routes to the current workstation", () => {
  test("session-scoped detached window labels are authorized by the Tauri capability", () => {
    expect(capability.webviews).toEqual(expect.arrayContaining(detachedPanelCapabilityPatterns));
    for (const panelId of PANEL_IDS) {
      const baseLabel = PANEL_CONFIG[panelId].label;
      const runtimeLabel = `${baseLabel}-sess-1790928082217571100`;
      expect(capability.webviews?.some((pattern) => capabilityPatternMatchesLabel(pattern, runtimeLabel))).toBe(true);
      expect(capability.webviews).not.toContain(baseLabel);
    }
  });

  test("the detached window stays open until the main window has docked it", () => {
    const start = controller.indexOf("export async function requestDockFromDetached");
    const end = controller.indexOf("export async function listenForPanelDockRequests", start);
    const body = controller.slice(start, end);
    expect(body).toContain("PANEL_DOCK_REQUESTED_EVENT");
    expect(body).toContain("parentSessionId");
    expect(body).not.toContain("getCurrentWebviewWindow().close");
  });

  test("the main window wakes the data owner, shows chat, and docks into the workstation", () => {
    const start = app.indexOf("function PanelOverlay(");
    const end = app.indexOf("function getDetachedPanelRoute", start);
    const body = app.slice(start, end);
    expect(body).toContain('setActiveViewRef.current("chat")');
    expect(body).toContain("openSessionStore(parentSessionId)");
    expect(body).toContain("dockDetachedPanelIntoCurrentWorkstation(panelId, parentSessionId)");
    expect(body).not.toContain("openPanelDocked(panelId, parentSessionId)");
  });

  test("the workstation surface is inserted before the detached window is closed", () => {
    const start = controller.indexOf("export async function dockDetachedPanelIntoCurrentWorkstation");
    const end = controller.indexOf("export async function closePanel", start);
    const body = controller.slice(start, end);
    const openAt = body.indexOf("openSessionWorkspaceSurface(parent");
    const closeAt = body.indexOf("detached.close()");
    expect(openAt).toBeGreaterThan(-1);
    expect(closeAt).toBeGreaterThan(openAt);
  });
});
