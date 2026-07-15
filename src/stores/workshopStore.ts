import { create } from "zustand";
import {
  soulCreate,
  soulList,
  soulReadPrompt,
  soulSaveManifest,
  soulSavePrompt,
  soulSetEnabled,
  type SoulManifestPatch,
  type SoulView,
} from "../ipc/souls";
import { skillsCreate, skillsList, type SkillSummary } from "../ipc/skills";

// Workshop state: souls + skills lists, and the prompt editor panel. Pulses
// come from pulseStore — the Workshop renders the same store the dashboard
// PulsePanel subscribes to so the two can never disagree.

interface WorkshopEditor {
  soulId: string;
  path: string;
  /** Content as loaded from disk; dirty = draft !== original. */
  original: string;
  draft: string;
  loading: boolean;
  saving: boolean;
  error: string | null;
}

interface WorkshopStore {
  souls: SoulView[];
  skills: SkillSummary[];
  loaded: boolean;
  loading: boolean;
  lastError: string | null;
  editor: WorkshopEditor | null;
  load: () => Promise<void>;
  openEditor: (soulId: string) => Promise<void>;
  closeEditor: () => void;
  setEditorDraft: (draft: string) => void;
  saveEditor: () => Promise<boolean>;
  setSoulTools: (soulId: string, tools: string[]) => Promise<void>;
  setSoulEnabled: (soulId: string, enabled: boolean) => Promise<void>;
  saveSoulMeta: (soulId: string, patch: SoulManifestPatch) => Promise<boolean>;
  createSoul: (name: string, description?: string) => Promise<SoulView | null>;
  createSkill: (name: string, description?: string) => Promise<SkillSummary | null>;
}

function errorText(error: unknown): string {
  if (error instanceof Error) return error.message;
  if (typeof error === "object" && error !== null && "message" in error) {
    return String((error as { message: unknown }).message);
  }
  return String(error);
}

export const useWorkshopStore = create<WorkshopStore>((set, get) => ({
  souls: [],
  skills: [],
  loaded: false,
  loading: false,
  lastError: null,
  editor: null,

  load: async () => {
    if (get().loading) return;
    set({ loading: true });
    try {
      const [souls, skills] = await Promise.all([soulList(), skillsList()]);
      set({ souls, skills, loaded: true, loading: false, lastError: null });
    } catch (error) {
      set({ loading: false, lastError: errorText(error) });
    }
  },

  openEditor: async (soulId) => {
    set({
      editor: {
        soulId,
        path: "",
        original: "",
        draft: "",
        loading: true,
        saving: false,
        error: null,
      },
    });
    try {
      const prompt = await soulReadPrompt(soulId);
      // The user may have closed or switched the editor while the read ran.
      if (get().editor?.soulId !== soulId) return;
      set({
        editor: {
          soulId,
          path: prompt.path,
          original: prompt.content,
          draft: prompt.content,
          loading: false,
          saving: false,
          error: prompt.exists ? null : "prompt file does not exist yet; saving will create it",
        },
      });
    } catch (error) {
      if (get().editor?.soulId !== soulId) return;
      set({
        editor: {
          soulId,
          path: "",
          original: "",
          draft: "",
          loading: false,
          saving: false,
          error: errorText(error),
        },
      });
    }
  },

  closeEditor: () => set({ editor: null }),

  setEditorDraft: (draft) => {
    const editor = get().editor;
    if (!editor) return;
    set({ editor: { ...editor, draft } });
  },

  saveEditor: async () => {
    const editor = get().editor;
    if (!editor || editor.saving || editor.loading) return false;
    set({ editor: { ...editor, saving: true, error: null } });
    try {
      const saved = await soulSavePrompt(editor.soulId, editor.draft);
      const current = get().editor;
      if (current?.soulId !== editor.soulId) return true;
      set({
        editor: {
          ...current,
          original: saved.content,
          draft: saved.content,
          path: saved.path,
          saving: false,
          error: null,
        },
      });
      return true;
    } catch (error) {
      const current = get().editor;
      if (current?.soulId === editor.soulId) {
        set({ editor: { ...current, saving: false, error: errorText(error) } });
      }
      return false;
    }
  },

  setSoulTools: async (soulId, tools) => {
    try {
      const patch: SoulManifestPatch = { tools };
      const updated = await soulSaveManifest(soulId, patch);
      set({ souls: get().souls.map((soul) => (soul.id === soulId ? updated : soul)) });
    } catch (error) {
      set({ lastError: errorText(error) });
    }
  },

  setSoulEnabled: async (soulId, enabled) => {
    try {
      const updated = await soulSetEnabled(soulId, enabled);
      set({ souls: get().souls.map((soul) => (soul.id === soulId ? updated : soul)) });
    } catch (error) {
      set({ lastError: errorText(error) });
    }
  },

  saveSoulMeta: async (soulId, patch) => {
    try {
      const updated = await soulSaveManifest(soulId, patch);
      set({ souls: get().souls.map((soul) => (soul.id === soulId ? updated : soul)) });
      return true;
    } catch (error) {
      set({ lastError: errorText(error) });
      return false;
    }
  },

  createSoul: async (name, description) => {
    try {
      const created = await soulCreate({ name, description });
      await get().load();
      return created;
    } catch (error) {
      set({ lastError: errorText(error) });
      return null;
    }
  },

  createSkill: async (name, description) => {
    try {
      const created = await skillsCreate({ name, description });
      await get().load();
      return created;
    } catch (error) {
      set({ lastError: errorText(error) });
      return null;
    }
  },
}));
