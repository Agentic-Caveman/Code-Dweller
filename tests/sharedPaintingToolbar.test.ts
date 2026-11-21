import { describe, expect, test } from "bun:test";
import {
  CAVE_WALL_TRAY_CONTROL_IDS,
  DRAWING_TOOLS,
  DRAWING_TOOL_BY_KEY,
  DRAWING_TOOL_ORDER,
  OVERLAY_ONLY_CONTROL_IDS,
  TOOLBAR_SHELL,
} from "../src/components/paintings/SharedPaintingToolbar";
import { readFileSync } from "fs";
import { join } from "path";

const root = join(import.meta.dir, "..");

function readSrc(rel: string): string {
  return readFileSync(join(root, rel), "utf8");
}

describe("shared painting toolbar metadata", () => {
  test("exposes exactly nine drawing tools with keys 1–9", () => {
    expect(DRAWING_TOOLS).toHaveLength(9);
    expect(DRAWING_TOOL_ORDER).toEqual([
      "select",
      "pen",
      "rect",
      "ellipse",
      "diamond",
      "arrow",
      "line",
      "text",
      "redact",
    ]);
    for (let i = 0; i < 9; i++) {
      expect(DRAWING_TOOLS[i].key).toBe(String(i + 1));
      expect(DRAWING_TOOL_BY_KEY[String(i + 1)]).toBe(DRAWING_TOOLS[i].tool);
    }
  });

  test("shell owns dimensions, button sizing, active styling, shortcuts, separators, hint", () => {
    expect(TOOLBAR_SHELL.buttonClass).toContain("h-8");
    expect(TOOLBAR_SHELL.buttonClass).toContain("w-8");
    expect(TOOLBAR_SHELL.activeClass).toContain("mode-accent");
    expect(TOOLBAR_SHELL.shortcutClass).toContain("text-micro");
    expect(TOOLBAR_SHELL.separatorClass).toContain("w-px");
    expect(TOOLBAR_SHELL.trayClass).toContain("rounded-surface");
    expect(TOOLBAR_SHELL.hintClass).toContain("mono");
    // Mathematical horizontal center independent of title width
    expect(TOOLBAR_SHELL.centerColumnClass).toContain("left-1/2");
    expect(TOOLBAR_SHELL.centerColumnClass).toContain("-translate-x-1/2");
  });

  test("both surfaces consume shared DRAWING_TOOLS / SharedDrawingToolButtons", () => {
    const cave = readSrc("src/components/paintings/CaveWallView.tsx");
    const overlay = readSrc("src/components/paintings/PaintOverlay.tsx");
    for (const src of [cave, overlay]) {
      expect(src).toContain('from "./SharedPaintingToolbar"');
      expect(src).toContain("SharedDrawingToolButtons");
      expect(src).toContain("DRAWING_TOOL_BY_KEY");
    }
    expect(overlay).toContain("DRAWING_TOOLS");
    expect(overlay).toContain("TOOLBAR_SHELL");
  });
});

describe("Cave Wall single header layout contract", () => {
  const cave = readSrc("src/components/paintings/CaveWallView.tsx");
  const shell = readSrc("src/components/paintings/SharedPaintingToolbar.tsx");

  test("uses one PaintingToolbarShell header region (no second full-width tool row)", () => {
    expect(cave).toContain("<PaintingToolbarShell");
    // Old second full-width row pattern
    expect(cave).not.toContain('className="flex shrink-0 items-center gap-0.5 border-b border-[var(--glass-border)] px-4 py-1.5"');
    // Only one toolbar shell usage in wall editor
    const shells = cave.split("<PaintingToolbarShell").length - 1;
    expect(shells).toBe(1);
  });

  test("left title cluster: Back, editable truncated title, dirty indicator", () => {
    expect(cave).toContain("CaveWallTitleCluster");
    expect(shell).toContain('data-testid="cave-wall-back"');
    expect(shell).toContain('data-testid="cave-wall-title"');
    expect(shell).toContain("truncate");
    expect(shell).toContain('data-testid="cave-wall-dirty"');
    expect(shell).toContain("unsaved");
  });

  test("centered tray inventory: pan, nine tools, lock, zoom, undo/redo, send, save", () => {
    for (const id of CAVE_WALL_TRAY_CONTROL_IDS) {
      if (id === "select" || id === "pen" || id === "rect" || id === "ellipse" || id === "diamond" || id === "arrow" || id === "line" || id === "text" || id === "redact") {
        // drawing tools come from SharedDrawingToolButtons
        continue;
      }
      expect(cave).toContain(`data-toolbar-control="${id}"`);
    }
    expect(cave).toContain("SharedDrawingToolButtons");
    expect(cave).toContain('data-toolbar-control="pan"');
    expect(cave).toContain('data-toolbar-control="lock"');
    expect(cave).toContain('data-toolbar-control="zoom-out"');
    expect(cave).toContain('data-toolbar-control="zoom-in"');
    expect(cave).toContain('data-toolbar-control="undo"');
    expect(cave).toContain('data-toolbar-control="redo"');
    expect(cave).toContain('data-toolbar-control="send"');
    expect(cave).toContain('data-toolbar-control="save"');
  });

  test("overlay-only anchor inspection, Hide, and Close are not on Cave Wall", () => {
    for (const id of OVERLAY_ONLY_CONTROL_IDS) {
      expect(cave).not.toContain(`data-toolbar-control="${id}"`);
    }
    expect(cave).not.toContain("Crosshair");
    expect(cave).not.toContain("<Eye ");
    expect(cave).not.toContain('title="Close overlay"');
  });

  test("hint is placed under centered tray via shell (not a second full-width row)", () => {
    expect(shell).toContain('data-testid="painting-toolbar-hint"');
    expect(shell).toContain("painting-toolbar-center");
    // Cave Wall passes hint prop
    expect(cave).toMatch(/hint=\{/);
  });

  test("title truncation + max width leave center independent of long titles", () => {
    // Left cluster caps width so long titles cannot push the absolute center tray
    expect(shell).toContain("max-w-[min(40%,280px)]");
    expect(shell).toContain("left-1/2");
    expect(shell).toContain("-translate-x-1/2");
    expect(shell).toContain("truncate");
  });

  test("narrow window: shell remains single row with absolute center column", () => {
    expect(shell).toContain("relative flex h-12 shrink-0 items-center");
    expect(shell).toContain("absolute left-1/2");
    // No second border-b tool strip in Cave Wall editor after shell
    const afterShell = cave.split("PaintingToolbarShell")[1] ?? "";
    expect(afterShell).not.toContain("flex shrink-0 items-center gap-0.5 border-b");
  });

  test("tray hangs BELOW the header bar, never vertically centered on it", () => {
    // Centering the column on the 48px header pokes the tray above the
    // container top where overflow-hidden and the window titlebar clip it.
    expect(TOOLBAR_SHELL.centerColumnClass).toContain("top-full");
    expect(TOOLBAR_SHELL.centerColumnClass).not.toContain("top-1/2");
    expect(TOOLBAR_SHELL.centerColumnClass).not.toContain("-translate-y-1/2");
  });
});

describe("painting interaction regressions", () => {
  const cave = readSrc("src/components/paintings/CaveWallView.tsx");
  const overlay = readSrc("src/components/paintings/PaintOverlay.tsx");

  test("Cave Wall never resyncs canvas.setTool from a render-coupled effect", () => {
    // The canvas hook returns a fresh identity every render; an effect keyed
    // on it re-runs setTool per render, wiping interaction/marquee/selection
    // mid-gesture — every tool appears dead. Tool selection must stay
    // imperative (selectWallTool) and the engine seeds via initialTool.
    expect(cave).not.toMatch(/useEffect\(\(\)\s*=>\s*\{[^}]*canvas\.setTool\(wallTool\)/);
    expect(cave).toContain("selectWallTool");
    expect(cave).toContain('initialTool: "select"');
  });

  test("overlay pointer→frame mapping goes through the svg rect, and the svg pins frame-space units", () => {
    // clientX/Y are rendered viewport px; frame space is captured-frame css
    // px. Equal only at 100% UI zoom with an unresized window — the mapping
    // must normalize via the live bounding rect, and the svg must pin its
    // user units to the captured frame via viewBox.
    expect(overlay).toContain("svgRef.current?.getBoundingClientRect()");
    expect(overlay).toMatch(/viewBox=\{`0 0 \$\{frameCssWidth\} \$\{frameCssHeight\}`\}/);
    // Fitted captures preserve their aspect ratio; unrestricted overlays still
    // use the original frame's coordinate system.
    expect(overlay).toContain('preserveAspectRatio={fitToViewport ? "xMidYMid meet" : "none"}');
    expect(overlay).toContain("containedFrameRect(rect.width, rect.height, frameCssWidth, frameCssHeight)");
    // Frame css size derives from the capture, not the live window.
    expect(overlay).toContain("frame.physicalWidth / frame.devicePixelRatio");
    expect(overlay).not.toContain("cssWidth: window.innerWidth");
  });
});
