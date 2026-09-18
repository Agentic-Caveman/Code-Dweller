import { describe, expect, test } from "vitest";
import type { ImageAssetRef } from "../src/ipc/sessionImageAssets";
import {
  hydrateSessionImageAttachments,
  persistImageAttachmentsForSession,
  rollbackImageAttachmentsForSession,
  serializeSessionMessages,
  type ChatTimelineMessage,
  type SmartPasteAttachment,
} from "../src/stores/chatHistoryStore";

const ref: ImageAssetRef = {
  schemaVersion: 1,
  assetId: "asset-1",
  sessionId: "session-1",
  sha256: "a".repeat(64),
  byteLength: 4,
  mimeType: "image/png",
  width: 640,
  height: 480,
  source: "pastedScreenshot",
};

const image: SmartPasteAttachment = {
  id: "attachment-1",
  filename: "shot.png",
  text: "",
  characterCount: 0,
  mode: "context",
  createdAt: 0,
  kind: "image",
  imageBase64: "AAAA",
  imageMeta: {
    width: 640,
    height: 480,
    mimeType: "image/png",
    byteLength: 4,
    source: "pastedScreenshot",
  },
  imageAsset: ref,
};

const userMessage = (attachment: SmartPasteAttachment): ChatTimelineMessage => ({
  id: "user-1",
  role: "user",
  content: "inspect this",
  attachments: [attachment],
  status: "ready",
  createdAt: 0,
});

const readStub = async () => ({ ...ref, imageBase64: "AAAA" });
const failingReadStub = async () => {
  throw new Error("asset missing");
};

describe("image evidence asset references", () => {
  test("serializing a referenced image omits its base64 cache", () => {
    const [saved] = serializeSessionMessages([userMessage(image)]);
    expect(saved.attachments?.[0]).toMatchObject({ imageAsset: expect.any(Object) });
    expect(saved.attachments?.[0]).not.toHaveProperty("imageBase64");
  });

  test("legacy inline-only image attachments never persist raw base64", () => {
    const [saved] = serializeSessionMessages([userMessage({ ...image, imageAsset: undefined })]);
    expect(saved.attachments?.[0]).not.toHaveProperty("imageBase64");
  });

  test("hydration fills the ephemeral cache without changing the durable reference", async () => {
    const hydrated = await hydrateSessionImageAttachments(
      "session-1",
      [userMessage({ ...image, imageBase64: undefined })],
      readStub,
    );
    expect(hydrated[0].attachments?.[0]).toMatchObject({
      imageAsset: ref,
      imageBase64: "AAAA",
      imageAssetStatus: "ready",
    });
  });

  test("a new inline image receives one durable reference while retaining its send cache", async () => {
    const { source: _source, ...savedReference } = ref;
    const saveCalls: Array<[string, string, string]> = [];
    const saved = await persistImageAttachmentsForSession(
      "session-1",
      [userMessage({ ...image, imageAsset: undefined }).attachments![0]],
      async (sessionId, imageBase64, mimeType) => {
        saveCalls.push([sessionId, imageBase64, mimeType]);
        return savedReference;
      },
    );
    expect(saved[0]).toMatchObject({ imageBase64: "AAAA", imageAsset: ref });
    expect(saveCalls).toEqual([["session-1", "AAAA", "image/png"]]);
  });

  test("a save failure keeps the inline cache usable and marks durable storage unavailable", async () => {
    const saved = await persistImageAttachmentsForSession(
      "session-1",
      [userMessage({ ...image, imageAsset: undefined }).attachments![0]],
      async () => {
        throw new Error("asset store unavailable");
      },
    );
    expect(saved[0]).toMatchObject({ imageBase64: "AAAA", imageAssetStatus: "unavailable" });
    expect(saved[0].imageAsset).toBeUndefined();
  });

  test("failed hydration preserves the reference and marks the image unavailable", async () => {
    const hydrated = await hydrateSessionImageAttachments(
      "session-1",
      [userMessage({ ...image, imageBase64: undefined })],
      failingReadStub,
    );
    expect(hydrated[0].attachments?.[0]).toMatchObject({
      imageAsset: ref,
      imageAssetStatus: "unavailable",
    });
    expect(hydrated[0].attachments?.[0]).not.toHaveProperty("imageBase64");
  });

  test("rollback deletes an asset this send created and drops its dangling reference", async () => {
    const deleteCalls: Array<[string, string]> = [];
    const before = { ...image, imageAsset: undefined };
    const after = { ...image, imageAssetStatus: "ready" as const };
    const [rolledBack] = await rollbackImageAttachmentsForSession(
      "session-1",
      [before],
      [after],
      async (sessionId, assetId) => {
        deleteCalls.push([sessionId, assetId]);
      },
    );
    expect(deleteCalls).toEqual([["session-1", "asset-1"]]);
    expect(rolledBack).not.toHaveProperty("imageAsset");
    // The inline cache survives, so a later save still records the image.
    expect(rolledBack.imageBase64).toBe("AAAA");
    expect(rolledBack.imageAssetStatus).toBeUndefined();
  });

  test("rollback leaves an asset the send did not create alone", async () => {
    const deleteCalls: string[] = [];
    const [rolledBack] = await rollbackImageAttachmentsForSession(
      "session-1",
      [image],
      [image],
      async (_sessionId, assetId) => {
        deleteCalls.push(assetId);
      },
    );
    expect(deleteCalls).toEqual([]);
    expect(rolledBack.imageAsset).toEqual(ref);
  });

  test("a failed delete keeps the reference rather than orphaning live bytes", async () => {
    const [rolledBack] = await rollbackImageAttachmentsForSession(
      "session-1",
      [{ ...image, imageAsset: undefined }],
      [image],
      async () => {
        throw new Error("delete failed");
      },
    );
    expect(rolledBack.imageAsset).toEqual(ref);
  });

  test("rollback is a no-op without an owning session", async () => {
    const deleteCalls: string[] = [];
    const [rolledBack] = await rollbackImageAttachmentsForSession(
      null,
      [{ ...image, imageAsset: undefined }],
      [image],
      async (_sessionId, assetId) => {
        deleteCalls.push(assetId);
      },
    );
    expect(deleteCalls).toEqual([]);
    expect(rolledBack.imageAsset).toEqual(ref);
  });
});
