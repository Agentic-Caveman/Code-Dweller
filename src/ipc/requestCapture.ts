import { invoke } from "../diagnostics/transitionInstrumentation";

export const REQUEST_CAPTURE_COMMANDS = {
  getState: "request_capture_get_state",
  updateSettings: "request_capture_update_settings",
  clear: "request_capture_clear",
} as const;

export type RequestCaptureRetention = "session" | "7_days" | "30_days" | "90_days" | "forever";
export type RequestCaptureStatus = "exact" | "sanitized";

export interface RequestCaptureSettings {
  schema: number;
  enabled: boolean;
  retention: RequestCaptureRetention;
  revision: number;
  updatedAt?: string | null;
}

export interface RequestCaptureState {
  settings: RequestCaptureSettings;
  artifactCount: number;
  storageBytes: number;
  capturePath: string;
}

export function requestCaptureGetState(): Promise<RequestCaptureState> {
  return invoke<RequestCaptureState>(REQUEST_CAPTURE_COMMANDS.getState);
}

export function requestCaptureUpdateSettings(
  enabled: boolean,
  retention: RequestCaptureRetention,
): Promise<RequestCaptureState> {
  return invoke<RequestCaptureState>(REQUEST_CAPTURE_COMMANDS.updateSettings, { enabled, retention });
}

export function requestCaptureClear(): Promise<RequestCaptureState> {
  return invoke<RequestCaptureState>(REQUEST_CAPTURE_COMMANDS.clear);
}
