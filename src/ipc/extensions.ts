import { invoke } from "../diagnostics/transitionInstrumentation";

export const EXTENSIONS_CHANGED_EVENT = "extensions-changed";

export interface ExtensionEntry {
  id: string;
  kind: "skill" | "command";
  namespace: string;
  origin: string;
  ownerPluginId?: string | null;
  sourceUri?: string | null;
  sourceRevision?: string | null;
  packagePath: string;
  version?: string | null;
  enabled: boolean;
  valid: boolean;
  diagnostics: string[];
  digest: string;
  registryRevision: number;
  description: string;
  disableModelInvocation: boolean;
  argumentHint?: string | null;
}

export interface ExtensionRegistrySnapshot {
  registryRevision: number;
  entries: ExtensionEntry[];
  plugins: Record<string, unknown>;
  integrationIssues?: Record<string, string>;
  excludedSkillEntries?: string[];
}

export interface ExtensionSkillInvocation {
  id: string;
  registryRevision: number;
  origin: string;
  version?: string | null;
  digest: string;
  content: string;
  args?: string | null;
  supportingFiles: string[];
}

export interface CommandExpansion {
  id: string;
  expanded: string;
  skills: string[];
  registryRevision: number;
}

export interface ExplicitSkillInvocationInput {
  id: string;
  args?: string;
  sessionId: string;
  invocationId?: string;
}

export async function extensionsSnapshot(): Promise<ExtensionRegistrySnapshot> {
  return invoke<ExtensionRegistrySnapshot>("extensions_snapshot");
}

export async function extensionsSkillInvoke(
  input: ExplicitSkillInvocationInput,
): Promise<ExtensionSkillInvocation> {
  return invoke<ExtensionSkillInvocation>("extensions_skill_invoke", {
    input: { ...input, explicit: true },
  });
}

export async function extensionsExpandCommand(id: string, args: string): Promise<CommandExpansion> {
  return invoke<CommandExpansion>("extensions_expand_command", { id, args });
}

export async function extensionsSetEnabled(
  id: string,
  enabled: boolean,
): Promise<ExtensionRegistrySnapshot> {
  return invoke<ExtensionRegistrySnapshot>("extensions_set_enabled", { id, enabled });
}

export async function extensionsPluginSkillSetIncluded(id: string, included: boolean): Promise<ExtensionRegistrySnapshot> {
  return invoke<ExtensionRegistrySnapshot>("extensions_plugin_skill_set_included", { id, included });
}
