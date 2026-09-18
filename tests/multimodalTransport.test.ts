// ---------------------------------------------------------------------------
// Multimodal transport contracts: image attachments (Cave Paintings, pasted
// screenshots) must reach vision routes as image parts, stay off text-only
// routes entirely, survive context appends unmangled, and block sends only
// when a painting would arrive at a blind model with nothing useful in it.
// ---------------------------------------------------------------------------

import { describe, expect, test } from "vitest";
import {
  appendToLastUserPayloadMessage,
  attachmentModelContext,
  paintingBlockedForTextOnlyRoute,
  toModelHistory,
  PAINTING_NEEDS_VISION_MESSAGE,
  type ChatTimelineMessage,
  type ModelContentPart,
  type SmartPasteAttachment,
} from "../src/stores/chatHistoryStore";

function paintingAttachment(overrides: Partial<SmartPasteAttachment> = {}): SmartPasteAttachment {
  return {
    id: "att-1",
    filename: "cave-painting.md",
    text: "Cave Painting: test\nS1: rectangle at x=1 y=2 w=3 h=4",
    characterCount: 40,
    mode: "context",
    createdAt: 0,
    kind: "painting",
    imageBase64: "aGVsbG8=",
    imageMeta: { width: 1920, height: 1080, mimeType: "image/png", byteLength: 6, source: "painting" },
    ...overrides,
  };
}

function userMessage(attachments: SmartPasteAttachment[]): ChatTimelineMessage {
  return {
    id: "msg-1",
    role: "user",
    content: "look at this",
    attachments,
    status: "ready",
    createdAt: 0,
  };
}

const assetRef = {
  schemaVersion: 1,
  assetId: "asset-1",
  sessionId: "session-1",
  sha256: "a".repeat(64),
  byteLength: 6,
  mimeType: "image/png",
  width: 1920,
  height: 1080,
  source: "painting",
} as const;

describe("vision-gated image parts", () => {
  test("painting attachment emits image_url when the route supports vision", () => {
    const history = toModelHistory([userMessage([paintingAttachment()])], true);
    const content = history[0].content as ModelContentPart[];
    expect(Array.isArray(content)).toBe(true);
    const image = content.find((part) => part.type === "image_url");
    expect(image).toBeDefined();
    if (image?.type === "image_url") {
      expect(image.image_url.url.startsWith("data:image/png;base64,")).toBe(true);
    }
  });

  test("no image bytes leave the app when the route is text-only", () => {
    const history = toModelHistory([userMessage([paintingAttachment()])], false);
    expect(typeof history[0].content).toBe("string");
    expect(String(history[0].content)).not.toContain("aGVsbG8=");
    expect(String(history[0].content)).toContain("raster image is not included");
  });

  test("pasted screenshot uses its real mime type in the data url", () => {
    const screenshot = paintingAttachment({
      kind: "image",
      filename: "pasted-image.jpeg",
      text: "",
      imageMeta: { width: 640, height: 480, mimeType: "image/jpeg", byteLength: 6, source: "pastedScreenshot" },
    });
    const history = toModelHistory([userMessage([screenshot])], true);
    const content = history[0].content as ModelContentPart[];
    const image = content.find((part) => part.type === "image_url");
    if (image?.type === "image_url") {
      expect(image.image_url.url.startsWith("data:image/jpeg;base64,")).toBe(true);
    } else {
      throw new Error("image part missing");
    }
  });

  test("image attachment context tells text-only models the picture is absent", () => {
    const screenshot = paintingAttachment({ kind: "image", filename: "shot.png", text: "" });
    expect(attachmentModelContext(screenshot, 0, false)).toContain("cannot see images");
    expect(attachmentModelContext(screenshot, 0, true)).toContain("attached as an image");
  });

  test("a referenced vision attachment emits an image part only when hydrated", () => {
    const hydrated = toModelHistory([
      userMessage([paintingAttachment({ imageAsset: assetRef, imageBase64: "AAAA" })]),
    ], true);
    const unavailable = toModelHistory([
      userMessage([paintingAttachment({ imageAsset: assetRef, imageBase64: undefined, imageAssetStatus: "unavailable" })]),
    ], true);
    expect(Array.isArray(hydrated[0].content)).toBe(true);
    expect((hydrated[0].content as ModelContentPart[]).some((part) => part.type === "image_url")).toBe(true);
    expect(JSON.stringify(unavailable[0].content)).not.toContain("AAAA");
    expect(String(unavailable[0].content)).toContain("unavailable");
  });

  test("text-only history never includes a referenced image's bytes", () => {
    const history = toModelHistory([
      userMessage([paintingAttachment({ kind: "image", text: "", imageAsset: assetRef, imageBase64: "AAAA" })]),
    ], false);
    expect(JSON.stringify(history)).not.toContain("AAAA");
    expect(String(history[0].content)).toContain("cannot see images");
  });

  test("a referenced painting still triggers the existing text-only safety gate", () => {
    expect(paintingBlockedForTextOnlyRoute([
      paintingAttachment({ imageBase64: undefined, imageAsset: assetRef, hasUsefulAnchors: false }),
    ], false)).toBe(true);
  });
});

describe("appendToLastUserPayloadMessage with multimodal content", () => {
  test("array content appends context to the text part and preserves image parts", () => {
    const payload = [
      { role: "system", content: "sys" },
      {
        role: "user",
        content: [
          { type: "text", text: "original" },
          { type: "image_url", image_url: { url: "data:image/png;base64,AAAA" } },
        ] satisfies ModelContentPart[],
      },
    ];
    const next = appendToLastUserPayloadMessage(payload, "extra context");
    const content = next[1].content as ModelContentPart[];
    expect(content).toHaveLength(2);
    expect(content[0]).toEqual({ type: "text", text: "original\n\nextra context" });
    expect(content[1]).toEqual({ type: "image_url", image_url: { url: "data:image/png;base64,AAAA" } });
    expect(JSON.stringify(next)).not.toContain("[object Object]");
  });

  test("array content without a text part gains one; string content appends as before", () => {
    const payload = [
      { role: "user", content: [{ type: "image_url", image_url: { url: "data:image/png;base64,AAAA" } }] },
    ];
    const next = appendToLastUserPayloadMessage(payload, "ctx");
    const content = next[0].content as ModelContentPart[];
    expect(content).toHaveLength(2);
    expect(content[1]).toEqual({ type: "text", text: "ctx" });

    const textual = appendToLastUserPayloadMessage([{ role: "user", content: "hi" }], "ctx");
    expect(textual[0].content).toBe("hi\n\nctx");
  });
});

describe("text-only route painting gate", () => {
  test("blocks only image-bearing paintings with no useful anchors", () => {
    const noAnchors = paintingAttachment({ hasUsefulAnchors: false });
    const withAnchors = paintingAttachment({ hasUsefulAnchors: true });
    expect(paintingBlockedForTextOnlyRoute([noAnchors], false)).toBe(true);
    expect(paintingBlockedForTextOnlyRoute([withAnchors], false)).toBe(false);
    // Vision route: never blocked.
    expect(paintingBlockedForTextOnlyRoute([noAnchors], true)).toBe(false);
    // Manifest-only painting (no image) is plain text context — allowed.
    expect(paintingBlockedForTextOnlyRoute([paintingAttachment({ imageBase64: undefined, hasUsefulAnchors: false })], false)).toBe(false);
    // Plain pasted screenshots are silently kept off text-only routes, not blocked.
    expect(paintingBlockedForTextOnlyRoute([paintingAttachment({ kind: "image", hasUsefulAnchors: false })], false)).toBe(false);
  });

  test("the block message names the requirement", () => {
    expect(PAINTING_NEEDS_VISION_MESSAGE).toContain("vision-capable model");
  });
});
