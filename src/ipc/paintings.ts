import { invoke } from "@tauri-apps/api/core";

export interface CapturedFrame {
  pngBase64: string;
  physicalWidth: number;
  physicalHeight: number;
  devicePixelRatio: number;
  capturedAt: string;
}

export interface SavedCapture {
  filePath: string;
  bytes: number;
}

export async function captureAppFrame(): Promise<CapturedFrame> {
  return invoke<CapturedFrame>("capture_app_frame");
}

export async function saveCaptureSpike(pngBase64: string): Promise<SavedCapture> {
  return invoke<SavedCapture>("save_capture_spike", { pngBase64 });
}

export async function revealCaptureSpike(filePath: string): Promise<void> {
  return invoke<void>("reveal_capture_spike", { filePath });
}

// ---------------------------------------------------------------------------
// Painting persistence
// ---------------------------------------------------------------------------

export interface PaintingDocumentDto {
  schemaVersion: number;
  painting: Record<string, unknown>;
}

export interface PaintingSummaryDto {
  id: string;
  title: string;
  createdAt: string;
  updatedAt: string;
  workspaceRoot: string | null;
  objectCount: number;
  incognito: boolean;
  thumbnailAsset: string | null;
}

export interface PaintingAssetRefDto {
  assetId: string;
  filePath: string;
  bytes: number;
}

export async function paintingSave(id: string | null, document: PaintingDocumentDto): Promise<PaintingSummaryDto> {
  return invoke<PaintingSummaryDto>("painting_save", { id, document });
}

export async function paintingOpen(id: string): Promise<PaintingDocumentDto> {
  return invoke<PaintingDocumentDto>("painting_open", { id });
}

export async function paintingList(): Promise<PaintingSummaryDto[]> {
  return invoke<PaintingSummaryDto[]>("painting_list");
}

export async function paintingDelete(id: string): Promise<void> {
  return invoke<void>("painting_delete", { id });
}

export async function paintingSaveAsset(id: string, pngBase64: string): Promise<PaintingAssetRefDto> {
  return invoke<PaintingAssetRefDto>("painting_save_asset", { id, pngBase64 });
}

export async function paintingReadAsset(id: string, assetId: string): Promise<string> {
  return invoke<string>("painting_read_asset", { id, assetId });
}
