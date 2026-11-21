import { invoke } from "../diagnostics/transitionInstrumentation";

export const SKILL_COMMANDS = {
  list: "skills_list",
  read: "skills_read",
  readForEdit: "skills_read_for_edit",
  create: "skills_create",
  update: "skills_update",
  delete: "skills_delete",
} as const;

export type SkillOrigin = "user" | "generated" | "sandbox";

export interface SkillSummary {
  /** File stem; stable across edits and the /skill invocation key. */
  id: string;
  name: string;
  description: string;
  confidence: number | null;
  origin: SkillOrigin;
  path: string;
  /** A lower-priority dir holds a same-id skill this one hides. */
  shadowsDuplicate: boolean;
  validationError?: string | null;
}

export interface SkillBody {
  id: string;
  name: string;
  origin: SkillOrigin;
  content: string;
}

function hasTauriRuntime() {
  return Boolean((globalThis as { __TAURI_INTERNALS__?: unknown }).__TAURI_INTERNALS__);
}

async function fetchDevSkillJson<T>(path: string): Promise<T> {
  const response = await fetch(path, { cache: "no-store" });
  if (!response.ok) throw new Error(`Skill fallback unavailable: ${path}`);
  return response.json() as Promise<T>;
}

export async function skillsList(): Promise<SkillSummary[]> {
  try {
    return await invoke<SkillSummary[]>(SKILL_COMMANDS.list);
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevSkillJson<SkillSummary[]>("/__codedweller/skills-list");
  }
}

export async function skillsRead(id: string): Promise<SkillBody> {
  try {
    return await invoke<SkillBody>(SKILL_COMMANDS.read, { id });
  } catch (error) {
    if (hasTauriRuntime()) throw error;
    return fetchDevSkillJson<SkillBody>(`/__codedweller/skills-read/${encodeURIComponent(id)}`);
  }
}

export async function skillsReadForEdit(id: string): Promise<SkillBody> {
  return invoke<SkillBody>(SKILL_COMMANDS.readForEdit, { id });
}

export interface SkillCreateInput {
  name: string;
  description: string;
  instructions: string;
}

export async function skillsCreate(input: SkillCreateInput): Promise<SkillSummary> {
  return invoke<SkillSummary>(SKILL_COMMANDS.create, { input });
}

export interface SkillUpdateInput {
  id: string;
  content: string;
  expectedContent: string;
}

export async function skillsUpdate(input: SkillUpdateInput): Promise<SkillBody> {
  return invoke<SkillBody>(SKILL_COMMANDS.update, { input });
}

export async function skillsDelete(id: string): Promise<void> {
  return invoke<void>(SKILL_COMMANDS.delete, { id });
}
