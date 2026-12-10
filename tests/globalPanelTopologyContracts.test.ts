import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";

/**
 * Where the global panels sit in the tree.
 *
 * `globalPanelProviderBoundary.test.tsx` drives the mechanism — a surface
 * publishing what it renders, a bridge re-providing it, the real panels
 * underneath. What it cannot see is whether the shell actually puts the panels
 * under that bridge, and the shell is where the bug was: every panel component
 * was correct on its own and threw anyway, because of where it was rendered.
 */

const app = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");

/** The source spans wrapped by one component's open/close tags. */
function regionsWrappedBy(source: string, tag: string): Array<[number, number]> {
  const regions: Array<[number, number]> = [];
  const open = new RegExp(`<${tag}[\\s>]`, "g");
  for (let match = open.exec(source); match; match = open.exec(source)) {
    const close = source.indexOf(`</${tag}>`, match.index);
    if (close === -1) continue;
    regions.push([match.index, close]);
  }
  return regions;
}

function occurrences(source: string, tag: string): number[] {
  const found: number[] = [];
  const pattern = new RegExp(`<${tag}[\\s/>]`, "g");
  for (let match = pattern.exec(source); match; match = pattern.exec(source)) found.push(match.index);
  return found;
}

function bodyOf(source: string, name: string): string {
  const start = source.indexOf(`\nfunction ${name}(`);
  expect(start).toBeGreaterThan(-1);
  const end = source.indexOf("\nfunction ", start + 1);
  return source.slice(start, end === -1 ? source.length : end);
}

function isInside(regions: Array<[number, number]>, index: number): boolean {
  return regions.some(([start, end]) => index > start && index < end);
}

describe("globally rendered panels sit under a surface's providers", () => {
  test("the panel overlay is bridged to the focused surface", () => {
    const bridged = regionsWrappedBy(app, "FocusedSurfacePanelProviders");
    const overlays = occurrences(app, "PanelOverlay");

    expect(bridged.length).toBeGreaterThan(0);
    expect(overlays).toHaveLength(1);
    expect(isInside(bridged, overlays[0])).toBe(true);
  });

  test("the workspace-hosted panels are bridged to the surface whose workspace they are", () => {
    const workspace = bodyOf(app, "SessionWorkspaceLayout");
    const bridged = regionsWrappedBy(workspace, "SessionPanelProviders");

    // Moving a panel between session tab groups must not change its owner.
    // Explicit session providers also survive closing the owner's chat view.
    expect(workspace).toContain("<SessionPanelProviders sessionId={parentSessionId}>");
    expect(workspace).toContain("surface.ownerSessionId ?? null");
    expect(bodyOf(app, "SessionWorkspaceLayout")).not.toContain('surfaceId="surface-1"');
    // The workspace hosts the dedicated panels now; the legacy viewport is no
    // longer one of them, so the surfaces to check are the ones it replaced.
    for (const tag of ["LiveDiffPanel", "CodePanel", "ArtifactsTab"]) {
      const rendered = occurrences(workspace, tag);
      expect(rendered.length).toBeGreaterThan(0);
      for (const index of rendered) expect(isInside(bridged, index)).toBe(true);
    }
  });

  test("a surface registers the Code Mode runtime it renders against its own id", () => {
    // Without the surface id there is nothing to register a blank surface's
    // runtime under, and the blank surface is exactly when Project Root has no
    // session to be looked up by.
    expect(bodyOf(app, "ChatSurface")).toContain(
      "useOwnedCodeModeStore(surfaceId, sessionId, surfaceSessionId)",
    );
  });

  test("left-rail chrome names the session it means instead of inheriting one", () => {
    // The rail is drawn by `Frame` on Models, Sessions and Settings, where no
    // surface is mounted to inherit from.
    const drawer = bodyOf(app, "ChatSessionsDrawer");
    expect(drawer).not.toContain("useCodeModeStoreForSurface()");
    expect(drawer).not.toContain("useChatHistoryStoreForSurface()");
    expect(drawer).toContain("findCodeModeStore(patch.sessionId)");
  });
});
