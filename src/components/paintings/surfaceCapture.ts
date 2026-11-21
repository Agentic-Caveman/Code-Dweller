import { captureAppFrame, type CapturedFrame } from "../../ipc/paintings";

interface ViewportSize {
  width: number;
  height: number;
}

interface SurfaceRectangle {
  left: number;
  top: number;
  width: number;
  height: number;
}

/** Map a DOM surface into the physical pixel grid of the captured WebView. */
export function surfaceCropPixels(
  frame: Pick<CapturedFrame, "physicalWidth" | "physicalHeight">,
  rectangle: SurfaceRectangle,
  viewport: ViewportSize,
) {
  if (
    ![frame.physicalWidth, frame.physicalHeight, rectangle.left, rectangle.top,
      rectangle.width, rectangle.height, viewport.width, viewport.height]
      .every((value) => Number.isFinite(value)) ||
    frame.physicalWidth <= 0 || frame.physicalHeight <= 0 ||
    viewport.width <= 0 || viewport.height <= 0 ||
    rectangle.width <= 0 || rectangle.height <= 0
  ) {
    throw new Error("Invalid image surface or capture dimensions");
  }
  const xScale = frame.physicalWidth / viewport.width;
  const yScale = frame.physicalHeight / viewport.height;
  const x = Math.max(0, Math.min(frame.physicalWidth, Math.floor(rectangle.left * xScale)));
  const y = Math.max(0, Math.min(frame.physicalHeight, Math.floor(rectangle.top * yScale)));
  const right = Math.max(0, Math.min(frame.physicalWidth, Math.ceil((rectangle.left + rectangle.width) * xScale)));
  const bottom = Math.max(0, Math.min(frame.physicalHeight, Math.ceil((rectangle.top + rectangle.height) * yScale)));
  if (right <= x || bottom <= y) throw new Error("Image surface lies outside the captured window");
  return { x, y, width: right - x, height: bottom - y, pixelRatio: xScale };
}

/**
 * Capture exactly the on-screen portion belonging to a surface, not its
 * surrounding app chrome. CapturePreview still supplies the source pixels;
 * the surface's DOM bounds specify the crop. We never silently substitute a
 * whole-window screenshot if the requested target is missing.
 */
export async function captureSurfaceFrame(surface: HTMLElement | null): Promise<CapturedFrame> {
  if (!surface) throw new Error("The image surface is unavailable");
  const frame = await captureAppFrame();
  const bounds = surfaceCropPixels(frame, surface.getBoundingClientRect(), {
    width: window.innerWidth,
    height: window.innerHeight,
  });
  const image = new Image();
  image.src = `data:image/png;base64,${frame.pngBase64}`;
  await image.decode();
  const canvas = document.createElement("canvas");
  canvas.width = bounds.width;
  canvas.height = bounds.height;
  const context = canvas.getContext("2d");
  if (!context) throw new Error("Canvas 2D unavailable for image surface capture");
  context.drawImage(
    image, bounds.x, bounds.y, bounds.width, bounds.height,
    0, 0, bounds.width, bounds.height,
  );
  return {
    ...frame,
    pngBase64: canvas.toDataURL("image/png").split(",")[1]!,
    physicalWidth: bounds.width,
    physicalHeight: bounds.height,
    devicePixelRatio: bounds.pixelRatio,
  };
}
