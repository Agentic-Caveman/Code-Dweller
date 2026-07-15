import { invoke } from "../diagnostics/transitionInstrumentation";

export const SOUL_COMMANDS = {
  list: "soul_registry_list",
  readPrompt: "soul_registry_read_prompt",
  savePrompt: "soul_registry_save_prompt",
  saveManifest: "soul_registry_save_manifest",
  setEnabled: "soul_registry_set_enabled",
  create: "soul_registry_create",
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

export async function soulCreate(input: SoulCreateInput): Promise<SoulView> {
  return invoke<SoulView>(SOUL_COMMANDS.create, { input });
}
