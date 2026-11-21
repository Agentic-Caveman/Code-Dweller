import { invoke } from "../diagnostics/transitionInstrumentation";
import type { ModelProfile } from "./sidecar";

export const MODEL_PROFILE_COMMANDS = {
  load: "load_model_profile",
  save: "save_model_profile",
  getLocalPrepickStatuses: "get_local_model_prepick_statuses",
} as const;

/** Only a local model with a successfully validated load profile can be
 * selected as a scheduled Pulse route. `contextMax` is that profile's ctxSize,
 * not the model's GGUF-advertised context length. */
export interface LocalModelPrepickStatus {
  ready: boolean;
  reason?: string | null;
  contextMax?: number | null;
}

export type LocalModelPrepickStatuses = Record<string, LocalModelPrepickStatus>;

export async function getLocalModelPrepickStatuses(): Promise<LocalModelPrepickStatuses> {
  return invoke<LocalModelPrepickStatuses>(MODEL_PROFILE_COMMANDS.getLocalPrepickStatuses);
}

export interface ModelProfileSaveResult {
  modelId: string;
  profile: ModelProfile;
  profilePath: string;
  snapshotId: string | null;
  atomicWrite: boolean;
  dataRoot: string;
  timestamp: string;
}



export async function loadModelProfile(modelId: string): Promise<ModelProfile> {
  return invoke<ModelProfile>(MODEL_PROFILE_COMMANDS.load, { modelId });
}

export async function saveModelProfile(modelId: string, profile: ModelProfile): Promise<ModelProfileSaveResult> {
  return invoke<ModelProfileSaveResult>(MODEL_PROFILE_COMMANDS.save, { modelId, profile });
}
