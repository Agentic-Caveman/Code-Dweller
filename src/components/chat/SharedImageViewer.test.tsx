import { afterEach, describe, expect, it, vi } from "vitest";
import { act } from "react";
import TestRenderer from "react-test-renderer";

const { captureSurfaceFrame } = vi.hoisted(() => ({ captureSurfaceFrame: vi.fn() }));
const { saveViewerImage } = vi.hoisted(() => ({ saveViewerImage: vi.fn() }));
vi.mock("../paintings/surfaceCapture", () => ({ captureSurfaceFrame }));
vi.mock("../../ipc/viewerImageSave", () => ({ saveViewerImage }));
vi.mock("react-dom", async (original) => ({
  ...await original<typeof import("react-dom")>(),
  createPortal: (children: React.ReactNode) => children,
}));

import { SharedImageViewer } from "./SharedImageViewer";

afterEach(() => {
  vi.unstubAllGlobals();
  captureSurfaceFrame.mockReset();
  saveViewerImage.mockReset();
});

describe("SharedImageViewer", () => {
  it("uses native Save As for the displayed image rather than a WebView2 download link", async () => {
    vi.stubGlobal("document", {
      body: { style: { overflow: "auto" } },
      addEventListener: vi.fn(), removeEventListener: vi.fn(),
    });
    saveViewerImage.mockResolvedValue("C:\\Users\\tester\\Pictures\\capture.png");
    let view!: TestRenderer.ReactTestRenderer;
    await act(async () => { view = TestRenderer.create(
      <SharedImageViewer title="Browser screenshot"
        images={[{ src: "data:image/png;base64,first" }, { src: "data:image/png;base64,second" }]}
        downloadName="capture.png" onClose={vi.fn()} />,
    ); });
    expect(view.root.findAllByType("a")).toHaveLength(0);
    await act(async () => view.root.findByProps({ "aria-label": "Next photo" }).props.onClick());
    await act(async () => await view.root.findByProps({ "aria-label": "Download image" }).props.onClick());
    expect(saveViewerImage).toHaveBeenCalledOnce();
    expect(saveViewerImage).toHaveBeenCalledWith("data:image/png;base64,second", "capture.png");
    expect(view.root.findAllByProps({ role: "alert" })).toHaveLength(0);
    await act(async () => view.unmount());
  });

  it("reports save failures instead of silently doing nothing", async () => {
    vi.stubGlobal("document", {
      body: { style: { overflow: "auto" } },
      addEventListener: vi.fn(), removeEventListener: vi.fn(),
    });
    saveViewerImage.mockRejectedValue(new Error("could not save image: access denied"));
    let view!: TestRenderer.ReactTestRenderer;
    await act(async () => { view = TestRenderer.create(
      <SharedImageViewer title="Browser screenshot"
        images={[{ src: "data:image/png;base64,first" }]}
        downloadName="capture.png" onClose={vi.fn()} />,
    ); });
    await act(async () => await view.root.findByProps({ "aria-label": "Download image" }).props.onClick());
    expect(view.root.findByProps({ role: "alert" }).children.join("")).toContain("access denied");
    await act(async () => view.unmount());
  });

  it("keeps the source stable while zooming and switching images", async () => {
    vi.stubGlobal("document", {
      body: { style: { overflow: "auto" } },
      addEventListener: vi.fn(), removeEventListener: vi.fn(),
    });
    let view!: TestRenderer.ReactTestRenderer;
    const images = [
      { src: "https://upload.wikimedia.org/first.jpg", alt: "First", credit: "First · CC BY" },
      { src: "https://upload.wikimedia.org/second.jpg", alt: "Second", credit: "Second · CC BY" },
    ];
    await act(async () => { view = TestRenderer.create(
      <SharedImageViewer images={images} title="Place photos" onClose={vi.fn()} />,
    ); });
    const selected = () => view.root.findByProps({ alt: "First" });
    expect(selected().props.src).toBe(images[0]!.src);
    await act(async () => view.root.findByProps({ "aria-label": "Zoom in" }).props.onClick());
    expect(selected().props.src).toBe(images[0]!.src);
    expect(selected().props.style.transform).toContain("scale(1.5)");
    await act(async () => view.root.findByProps({ "aria-label": "Next photo" }).props.onClick());
    expect(view.root.findByProps({ alt: "Second" }).props.src).toBe(images[1]!.src);
    await act(async () => view.unmount());
  });

  it("hands its visible frame to the existing Cave Paintings overlay", async () => {
    vi.stubGlobal("document", {
      body: { style: { overflow: "auto" } },
      addEventListener: vi.fn(), removeEventListener: vi.fn(),
    });
    const dispatchEvent = vi.fn();
    vi.stubGlobal("window", { dispatchEvent });
    vi.stubGlobal("CustomEvent", class {
      type: string;
      detail: unknown;
      constructor(type: string, options: { detail: unknown }) {
        this.type = type;
        this.detail = options.detail;
      }
    });
    vi.stubGlobal("requestAnimationFrame", (callback: () => void) => callback());
    const frame = { pngBase64: "image-data", physicalWidth: 900, physicalHeight: 700, devicePixelRatio: 1 };
    captureSurfaceFrame.mockResolvedValue(frame);
    const onClose = vi.fn();
    const imageSurface = { tag: "viewer-content" };
    let view!: TestRenderer.ReactTestRenderer;
    await act(async () => { view = TestRenderer.create(
      <SharedImageViewer images={[{ src: "data:image/png;base64,abcd" }]}
        title="Pasted image" onClose={onClose} />,
      { createNodeMock: (element) => element.props["data-image-viewer-surface"] ? imageSurface : null },
    ); });
    await act(async () => { await view.root.findByProps({ "aria-label": "Annotate image" }).props.onClick(); });
    expect(captureSurfaceFrame).toHaveBeenCalledTimes(1);
    expect(captureSurfaceFrame).toHaveBeenCalledWith(imageSurface);
    expect(onClose).toHaveBeenCalledTimes(1);
    expect(dispatchEvent).toHaveBeenCalledWith(expect.objectContaining({
      type: "cave-paintings:open",
      detail: { frame, fitToViewport: true },
    }));
    await act(async () => view.unmount());
  });

  it("excludes viewer chrome and navigation from the captured frame", async () => {
    vi.stubGlobal("document", {
      body: { style: { overflow: "auto" } },
      addEventListener: vi.fn(), removeEventListener: vi.fn(),
    });
    const frames: FrameRequestCallback[] = [];
    vi.stubGlobal("requestAnimationFrame", (callback: FrameRequestCallback) => {
      frames.push(callback);
      return frames.length;
    });
    const captured = {
      pngBase64: "clean-frame", physicalWidth: 1600, physicalHeight: 900, devicePixelRatio: 1,
    };
    let view!: TestRenderer.ReactTestRenderer;
    const close = vi.fn();
    captureSurfaceFrame.mockImplementation(() => {
      expect(view.root.findByProps({ "data-shared-image-viewer": true }).props["data-painting-capture"]).toBe(true);
      const chrome = view.root.findAllByProps({ "data-image-viewer-chrome": true });
      expect(chrome).toHaveLength(2);
      expect(chrome.every((element) => element.props.className.includes("invisible"))).toBe(true);
      expect(view.root.findAllByProps({ "aria-label": "Previous photo" })).toHaveLength(0);
      expect(view.root.findAllByProps({ "aria-label": "Next photo" })).toHaveLength(0);
      return Promise.resolve(captured);
    });
    await act(async () => { view = TestRenderer.create(
      <SharedImageViewer title="Message images" onClose={close} images={[
        { src: "data:image/png;base64,one" }, { src: "data:image/png;base64,two" },
      ]} />,
    ); });
    await act(async () => view.root.findByProps({ "aria-label": "Annotate image" }).props.onClick());
    expect(captureSurfaceFrame).not.toHaveBeenCalled();
    expect(view.root.findByProps({ "data-shared-image-viewer": true }).props["data-painting-capture"]).toBe(true);
    await act(async () => { frames.shift()?.(0); });
    expect(captureSurfaceFrame).not.toHaveBeenCalled();
    await act(async () => { frames.shift()?.(0); await Promise.resolve(); });
    expect(captureSurfaceFrame).toHaveBeenCalledOnce();
    expect(close).toHaveBeenCalledOnce();
    await act(async () => view.unmount());
  });

  it("restores viewer controls if the clean capture fails", async () => {
    vi.stubGlobal("document", {
      body: { style: { overflow: "auto" } },
      addEventListener: vi.fn(), removeEventListener: vi.fn(),
    });
    vi.stubGlobal("requestAnimationFrame", (callback: FrameRequestCallback) => callback(0));
    captureSurfaceFrame.mockRejectedValue(new Error("Screenshot unavailable"));
    let view!: TestRenderer.ReactTestRenderer;
    const close = vi.fn();
    await act(async () => { view = TestRenderer.create(
      <SharedImageViewer title="Photo" images={[{ src: "data:image/png;base64,one" }]} onClose={close} />,
    ); });
    await act(async () => view.root.findByProps({ "aria-label": "Annotate image" }).props.onClick());
    expect(view.root.findByProps({ "data-shared-image-viewer": true }).props["data-painting-capture"]).toBe(false);
    expect(view.root.findByProps({ "data-image-viewer-chrome": true }).props.className).not.toContain("invisible");
    expect(view.root.findByProps({ role: "alert" }).children.join("")).toContain("Screenshot unavailable");
    expect(close).not.toHaveBeenCalled();
    expect(view.root.findByProps({ "aria-label": "Annotate image" }).props.disabled).toBe(false);
    await act(async () => view.unmount());
  });
});
