import { invoke } from "../diagnostics/transitionInstrumentation";
import type { ModelProfile } from "./sidecar";

export const MODEL_PROFILE_COMMANDS = {
  load: "load_model_profile",
  save: "save_model_profile",
} as const;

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
