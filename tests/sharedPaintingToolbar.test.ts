import { describe, expect, test } from "bun:test";
import { DRAWING_TOOLS, DRAWING_TOOL_BY_KEY, DRAWING_TOOL_ORDER } from "../src/components/paintings/SharedPaintingToolbar";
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
