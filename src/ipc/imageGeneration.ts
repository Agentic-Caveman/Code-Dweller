import { invoke } from "../diagnostics/transitionInstrumentation";

/** A stored generated image, rehydrated from disk. Chat history keeps the path,
 *  not the bytes (image-generation spec §7), so reopening a session reads the
 *  image back here rather than carrying base64 through session storage. */
export interface StoredGeneratedImage {
  path: string;
  mimeType: string;
  width: number;
  height: number;
  byteLength: number;
  imageBase64: string;
}

export async function generatedImageData(path: string): Promise<StoredGeneratedImage | null> {
  return invoke<StoredGeneratedImage | null>("generated_image_data", { path });
}

/** §5 — whether image generation can run at all, and why not when it cannot.
 *  The capability is provider-owned, not route-owned: it runs through ChatGPT
 *  whatever model is driving the conversation, so a local session still needs a
 *  connected subscription and the user is told so before committing. */
export interface ImageGenerationAvailability {
  available: boolean;
  providerId: string;
  disclosure: string;
  reason: string | null;
}

export async function imageGenerationAvailability(): Promise<ImageGenerationAvailability> {
  return invoke<ImageGenerationAvailability>("image_generation_availability");
}
