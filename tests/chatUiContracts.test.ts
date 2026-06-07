import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { contextRingMetrics } from "../src/components/chat/contextMetrics";
import { buildToolsDrawerItems } from "../src/components/toolsDrawerModel";

describe("contextRingMetrics", () => {
  test("uses rounded live context percent for label and stroke", () => {
    const metrics = contextRingMetrics(2_434, 115_712);

    expect(metrics.percent).toBe(2);
    expect(metrics.label).toBe("2");
    expect(metrics.strokeDashoffset).toBeCloseTo(66.15, 2);
  });

  test("clamps progress but preserves over-limit label", () => {
    const metrics = contextRingMetrics(150, 100);

    expect(metrics.percent).toBe(150);
    expect(metrics.label).toBe("150");
    expect(metrics.strokeDashoffset).toBe(0);
  });
});

describe("buildToolsDrawerItems", () => {
  test("replaces History with Sessions and uses accurate one-line terminal copy", () => {
    const items = buildToolsDrawerItems(false);

    expect(items.map((item) => item.title)).toEqual(["Viewport", "Task Board", "Terminal", "Sessions"]);
    expect(items.find((item) => item.title === "Terminal")?.meta).toBe("shell · project workspace");
    expect(items.every((item) => item.keyHint === null)).toBe(true);
  });

  test("keeps readable shortcut labels only when shortcuts are wired", () => {
    const items = buildToolsDrawerItems(true);

    expect(items.map((item) => item.keyHint)).toEqual(["Ctrl+\\", "Ctrl+B", "Ctrl+`", "Ctrl+Shift+S"]);
  });
});

describe("chat composer clipboard interactions", () => {
  test("does not wire a context menu clipboard probe on the composer", () => {
    const appSource = readFileSync(new URL("../src/App.tsx", import.meta.url), "utf8");
    const pasteHandlerMatch = appSource.match(/const handlePaste = \(event: ClipboardEvent<HTMLTextAreaElement>\) => \{[\s\S]*?\n  \};/);

    expect(appSource).not.toContain("onContextMenu={");
    expect(appSource).not.toContain("handleContextMenu");
    expect(pasteHandlerMatch?.[0]).toContain('event.clipboardData.getData("text/plain")');
  });
});
