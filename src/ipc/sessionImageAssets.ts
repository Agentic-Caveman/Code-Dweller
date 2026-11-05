import { invoke } from "../diagnostics/transitionInstrumentation";

export type ImageAssetSource = "painting" | "pastedScreenshot" | "fileImage";

export interface ImageAssetRef {
  schemaVersion: 1;
  assetId: string;
  sessionId: string;
  sha256: string;
  byteLength: number;
  mimeType: "image/png" | "image/jpeg" | "image/webp";
  width: number;
  height: number;
  source: ImageAssetSource;
}

export interface SessionImageAssetData
  extends Omit<ImageAssetRef, "schemaVersion" | "source"> {
  imageBase64: string;
}

type SessionImageAssetSaveResult = Omit<ImageAssetRef, "schemaVersion" | "source">;

const SESSION_IMAGE_ASSET_COMMANDS = {
  save: "session_image_asset_save",
  read: "session_image_asset_read",
  delete: "session_image_asset_delete",
} as const;

export async function saveSessionImageAsset(
  sessionId: string,
  imageBase64: string,
  mimeType: ImageAssetRef["mimeType"],
): Promise<Omit<ImageAssetRef, "source">> {
  const saved = await invoke<SessionImageAssetSaveResult>(SESSION_IMAGE_ASSET_COMMANDS.save, {
    sessionId,
    imageBase64,
    mimeType,
  });
  return { schemaVersion: 1, ...saved };
}

export async function readSessionImageAsset(
  sessionId: string,
  assetId: string,
): Promise<SessionImageAssetData> {
  return invoke<SessionImageAssetData>(SESSION_IMAGE_ASSET_COMMANDS.read, { sessionId, assetId });
}

/**
 * Removes one session-scoped asset. The backend treats a missing asset as
 * success, so this is safe to call on a rollback path that cannot know whether
 * the write landed.
 */
export async function deleteSessionImageAsset(
  sessionId: string,
  assetId: string,
): Promise<void> {
  await invoke<void>(SESSION_IMAGE_ASSET_COMMANDS.delete, { sessionId, assetId });
}
