import { invoke } from "../diagnostics/transitionInstrumentation";

export const SOUL_COMMANDS = {
  list: "soul_registry_list",
  readPrompt: "soul_registry_read_prompt",
  savePrompt: "soul_registry_save_prompt",
  saveManifest: "soul_registry_save_manifest",
  setEnabled: "soul_registry_set_enabled",
  setModelPreferences: "soul_registry_set_model_preferences",
  create: "soul_registry_create",
  listVersions: "soul_registry_list_versions",
  readVersion: "soul_registry_read_version",
  saveVersion: "soul_registry_save_version",
  createVersion: "soul_registry_create_version",
  activateVersion: "soul_registry_activate_version",
} as const;

export interface SoulView {
  id: string;
  displayName: string;
  description: string;
  promptFile: string;
  promptExists: boolean;
  tags: string[];
  tools: string[];
  /** Complete set this soul may ever hold; the tools dropdown offers exactly this. */
  permittedTools: string[];
  memoryAccess: boolean;
  enabled: boolean;
  canonical: boolean;
  structural: boolean;
  activeVersion: string;
  activeVersionName: string;
  /** Ranked preference list, first entry is preferred and later entries are fallbacks. */
  modelPreferences: SoulModelPreference[];
  /** Legacy persisted single preference, only used while old data migrates. */
  modelPreference?: SoulModelPreference | null;
}

export interface SoulModelBinding {
  kind: "local" | "frontier" | "api_key" | "subscription";
  providerId: string;
  modelId: string;
  contextMax: number;
}

export interface SoulModelPreference {
  modelBinding: SoulModelBinding;
  reasoningEffort?: string | null;
}

export interface SoulVersion { id: string; name: string }
export interface SoulVersionsView {
  soulId: string;
  activeVersion: string;
  versions: SoulVersion[];
}

export interface SoulPromptView {
  id: string;
  path: string;
  content: string;
  exists: boolean;
}

export interface SoulManifestPatch {
  description?: string;
  tags?: string[];
  tools?: string[];
  memoryAccess?: boolean;
  enabled?: boolean;
}

export interface SoulCreateInput {
  name: string;
  description?: string;
}

export async function soulList(): Promise<SoulView[]> {
  return invoke<SoulView[]>(SOUL_COMMANDS.list);
}

export async function soulReadPrompt(id: string): Promise<SoulPromptView> {
  return invoke<SoulPromptView>(SOUL_COMMANDS.readPrompt, { id });
}

export async function soulSavePrompt(id: string, content: string): Promise<SoulPromptView> {
  return invoke<SoulPromptView>(SOUL_COMMANDS.savePrompt, { id, content });
}

export async function soulSaveManifest(id: string, patch: SoulManifestPatch): Promise<SoulView> {
  return invoke<SoulView>(SOUL_COMMANDS.saveManifest, { id, patch });
}

export async function soulSetEnabled(id: string, enabled: boolean): Promise<SoulView> {
  return invoke<SoulView>(SOUL_COMMANDS.setEnabled, { id, enabled });
}

/** Saves the full priority order; an empty array clears Soul overrides. */
export async function soulSetModelPreferences(id: string, preferences: SoulModelPreference[]): Promise<SoulView> {
  return invoke<SoulView>(SOUL_COMMANDS.setModelPreferences, { id, preferences });
}

export async function soulCreate(input: SoulCreateInput): Promise<SoulView> {
  return invoke<SoulView>(SOUL_COMMANDS.create, { input });
}

export async function soulListVersions(id: string): Promise<SoulVersionsView> {
  return invoke<SoulVersionsView>(SOUL_COMMANDS.listVersions, { id });
}
export async function soulReadVersion(id: string, version: string): Promise<SoulPromptView> {
  return invoke<SoulPromptView>(SOUL_COMMANDS.readVersion, { id, version });
}
export async function soulSaveVersion(id: string, version: string, content: string): Promise<SoulPromptView> {
  return invoke<SoulPromptView>(SOUL_COMMANDS.saveVersion, { id, version, content });
}
export async function soulCreateVersion(id: string, name: string, content: string): Promise<SoulVersionsView> {
  return invoke<SoulVersionsView>(SOUL_COMMANDS.createVersion, { id, name, content });
}
export async function soulActivateVersion(id: string, version: string): Promise<SoulVersionsView> {
  return invoke<SoulVersionsView>(SOUL_COMMANDS.activateVersion, { id, version });
}
