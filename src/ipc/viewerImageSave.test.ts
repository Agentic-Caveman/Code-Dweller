import { beforeEach, describe, expect, test, vi } from "vitest";

const { invoke } = vi.hoisted(() => ({ invoke: vi.fn() }));
vi.mock("../diagnostics/transitionInstrumentation", () => ({ invoke }));

import { saveViewerImage } from "./viewerImageSave";

describe("viewer image Save As IPC", () => {
  beforeEach(() => invoke.mockReset());

  test("sends the displayed image and suggested filename to the native save dialog", async () => {
    invoke.mockResolvedValue("C:\\Users\\tester\\Pictures\\capture.png");
    const source = "data:image/png;base64,aGVsbG8=";
    await expect(saveViewerImage(source, "capture.png"))
      .resolves.toContain("capture.png");
    expect(invoke).toHaveBeenCalledWith("save_viewer_image", {
      imageDataUrl: source,
      suggestedName: "capture.png",
    });
  });

  test("rejects an unsupported source without claiming it saved", async () => {
    await expect(saveViewerImage("https://example.com/image.png", "capture.png"))
      .rejects.toThrow("isn't available as a local image");
    expect(invoke).not.toHaveBeenCalled();
  });

  test("a cancelled native dialog remains a cancellation", async () => {
    invoke.mockResolvedValue(null);
    await expect(saveViewerImage("data:image/jpeg;base64,aGVsbG8=", "photo.jpg"))
      .resolves.toBeNull();
  });
});
