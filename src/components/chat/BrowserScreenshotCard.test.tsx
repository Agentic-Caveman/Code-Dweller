import { act, createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import TestRenderer from "react-test-renderer";
import { describe, expect, test, vi } from "vitest";

const { readSessionImageAsset } = vi.hoisted(() => ({ readSessionImageAsset: vi.fn() }));
vi.mock("../../ipc/sessionImageAssets", () => ({ readSessionImageAsset }));
vi.mock("./SharedImageViewer", () => ({
  SharedImageViewer: ({ images, downloadName, onClose }: {
    images: Array<{ src: string; credit?: string }>;
    downloadName: string;
    onClose: () => void;
  }) => (
    <button type="button" data-screenshot-viewer data-source={images[0]?.credit}
      data-download-name={downloadName} onClick={onClose}>
      {images[0]?.src}
    </button>
  ),
}));
import { BrowserScreenshotCard } from "./BrowserScreenshotCard";
import { ToolTimelineBlock } from "./ToolTimelineBlock";
import type { ToolTimeline, ToolTimelineItem } from "../../lib/toolTimeline";

const capture: Extract<ToolTimelineItem, { kind: "browserCapture" }> = {
  kind: "browserCapture", id: "browser-capture:test-image", sessionId: "session-1",
  assetId: "test-image", sha256: "abcdef123456", width: 1200, height: 720,
  capturedAt: "2026-10-25T16:00:00Z", url: "https://example.com",
  toolName: "browser_screenshot",
};

describe("durable browser screenshot presentation", () => {
  test("keeps the inline screenshot free of cards, metadata, and extra controls", () => {
    const html = renderToStaticMarkup(createElement(BrowserScreenshotCard, { item: capture }));
    expect(html).toContain('data-browser-capture="test-image"');
    expect(html).toContain("Loading screenshot from session evidence");
    expect(html).not.toContain("Captured evidence");
    expect(html).not.toContain("rounded-surface");
    expect(html).not.toContain("border-[var(--border)]");
    expect(html).not.toContain("SHA-256");
    expect(html).not.toContain("1200×720");
    expect(html).not.toContain("2026-10-25T16:00:00Z");
    expect(html).not.toContain("Source:");
    expect(html).not.toContain("Save screenshot");
    expect(html).not.toContain("data:image/png;base64");
  });

  test("shows only the image inline and opens the unchanged shared viewer on click", async () => {
    readSessionImageAsset.mockResolvedValue({
      sessionId: capture.sessionId,
      assetId: capture.assetId,
      sha256: capture.sha256,
      mimeType: "image/png",
      imageBase64: "test-pixels",
      width: capture.width,
      height: capture.height,
      byteLength: 100,
    });
    let view!: TestRenderer.ReactTestRenderer;
    await act(async () => { view = TestRenderer.create(<BrowserScreenshotCard item={capture} />); });
    const image = view.root.findByProps({ alt: "Captured browser viewport" });
    expect(image.props.src).toBe("data:image/png;base64,test-pixels");
    expect(image.props.className).toContain("max-h-[480px]");
    expect(view.root.findAllByType("figure")).toHaveLength(0);
    expect(view.root.findAllByType("figcaption")).toHaveLength(0);
    expect(view.root.findAllByType("a")).toHaveLength(0);
    expect(view.root.findAllByProps({ "data-screenshot-viewer": true })).toHaveLength(0);

    await act(async () => view.root.findByProps({ "aria-label": "Open browser screenshot in image viewer" }).props.onClick());
    const viewer = view.root.findByProps({ "data-screenshot-viewer": true });
    expect(viewer.props["data-download-name"]).toBe("browser-evidence-test-image.png");
    expect(viewer.props["data-source"]).toBe("Captured from: https://example.com");
    await act(async () => viewer.props.onClick());
    expect(view.root.findAllByProps({ "data-screenshot-viewer": true })).toHaveLength(0);
    await act(async () => view.unmount());
  });

  test("screenshot is still visible after Task Work collapses", () => {
    const timeline = {
      schemaVersion: 1,
      host: { messageId: "assistant-1", source: "chat", requestId: "request-1" },
      items: [
        { kind: "toolGroup", id: "tools", title: "Browser", tools: [{
          toolCallId: "call-1", toolName: "browser_screenshot", status: "success",
          target: { summary: "Capture screenshot", activityTitle: "Capture screenshot" },
          correlation: { toolCallId: "call-1" },
        }] },
        capture,
      ],
    } as unknown as ToolTimeline;
    const html = renderToStaticMarkup(createElement(ToolTimelineBlock, { timeline, streaming: false, answerStarted: true }));
    expect(html).toContain('data-tool-timeline-task-work="true"');
    expect(html).toContain('data-browser-capture="test-image"');
  });
});
