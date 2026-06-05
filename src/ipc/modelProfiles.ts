import { invoke } from "../diagnostics/transitionInstrumentation";
import type { ModelProfile } from "./sidecar";

export const MODEL_PROFILE_COMMANDS = {
  load: "load_model_profile",
  save: "save_model_profile",
  runProbe: "model_profile_run_probe",
} as const;

export interface ModelProfileSaveResult {
  modelId: string;
  profile: ModelProfile;
  profilePath: string;
  snapshotId: string;
  atomicWrite: boolean;
  dataRoot: string;
  timestamp: string;
}

export interface ModelProfileProbeSummary {
  chunk: "T-06";
  dataRoot: string;
  modelId: string;
  mmprojId?: string | null;
  missingProfileReturnsDefaults: boolean;
  profileLoadsCorrectly: boolean;
  profileSavesWithSnapshot: boolean;
  atomicWriteUsed: boolean;
  flagsTranslated: boolean;
  embeddingModelPersisted: boolean;
  mmprojPersisted: boolean;
  spawnedArgs: string[];
  snapshotId: string;
  timestamp: string;
}

export async function loadModelProfile(modelId: string): Promise<ModelProfile> {
  return invoke<ModelProfile>(MODEL_PROFILE_COMMANDS.load, { modelId });
}

export async function saveModelProfile(modelId: string, profile: ModelProfile): Promise<ModelProfileSaveResult> {
  return invoke<ModelProfileSaveResult>(MODEL_PROFILE_COMMANDS.save, { modelId, profile });
}

export async function runModelProfileProbe(): Promise<ModelProfileProbeSummary> {
  return invoke<ModelProfileProbeSummary>(MODEL_PROFILE_COMMANDS.runProbe);
}
