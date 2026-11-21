import { create } from "zustand";
import {
  soulCreate,
  soulList,
  soulSaveManifest,
  soulSetModelPreferences,
  soulListVersions,
  soulReadVersion,
  soulSaveVersion,
  soulCreateVersion,
  soulActivateVersion,
  soulSetEnabled,
  type SoulManifestPatch,
  type SoulModelPreference,
  type SoulView,
  type SoulVersion,
  type SoulVersionsView,
} from "../ipc/souls";
import { skillsCreate, skillsList, skillsReadForEdit, skillsUpdate, type SkillBody, type SkillSummary } from "../ipc/skills";

// Workshop state: souls + skills lists, and the prompt editor panel. Pulses
// come from pulseStore — the Workshop renders the same store the dashboard
// PulsePanel subscribes to so the two can never disagree.

// Like Model Control Center, keep the selected section in the module-scoped
// store so navigating away and back doesn't reset the user's view.
export type WorkshopTab = "Souls" | "Pulse" | "Skills";

interface WorkshopEditor {
  soulId: string;
  versions: SoulVersion[];
  activeVersion: string;
  selectedVersion: string;
  path: string;
  /** Content as loaded from disk; dirty = draft !== original. */
  original: string;
  draft: string;
  loading: boolean;
  saving: boolean;
  error: string | null;
}

interface WorkshopStore {
  activeTab: WorkshopTab;
  setActiveTab: (tab: WorkshopTab) => void;
  souls: SoulView[];
  soulVersions: Record<string, SoulVersionsView>;
  soulVersionBusy: Record<string, boolean>;
  soulVersionErrors: Record<string, string | null>;
  soulModelBusy: Record<string, boolean>;
  soulModelErrors: Record<string, string | null>;
  skills: SkillSummary[];
  loaded: boolean;
  loading: boolean;
  lastError: string | null;
  editor: WorkshopEditor | null;
  load: () => Promise<void>;
  openEditor: (soulId: string) => Promise<void>;
  loadSoulVersions: (soulId: string) => Promise<void>;
  activateSoulVersionFromCard: (soulId: string, version: string) => Promise<boolean>;
  closeEditor: () => void;
  setEditorDraft: (draft: string) => void;
  saveEditor: () => Promise<boolean>;
  selectVersion: (version: string) => Promise<void>;
  createVersion: (name: string) => Promise<boolean>;
  activateVersion: () => Promise<boolean>;
  setSoulTools: (soulId: string, tools: string[]) => Promise<void>;
  setSoulEnabled: (soulId: string, enabled: boolean) => Promise<void>;
  setSoulModelPreferences: (soulId: string, preferences: SoulModelPreference[]) => Promise<boolean>;
  saveSoulMeta: (soulId: string, patch: SoulManifestPatch) => Promise<boolean>;
  createSoul: (name: string, description?: string) => Promise<SoulView | null>;
  createSkill: (name: string, description: string, instructions: string) => Promise<SkillSummary | null>;
  readSkill: (id: string) => Promise<SkillBody>;
  updateSkill: (id: string, content: string, expectedContent: string) => Promise<SkillBody>;
}

function errorText(error: unknown): string {
  if (error instanceof Error) return error.message;
  if (typeof error === "object" && error !== null && "message" in error) {
    return String((error as { message: unknown }).message);
  }
  return String(error);
}

// Changes to one Soul are serialized; quick successive checkbox clicks must
// not race to write stale manifests or redraw an older tool selection.
const pendingToolSaves = new Map<string, Promise<void>>();
const pendingSoulVersionLoads = new Map<string, Promise<void>>();

export const useWorkshopStore = create<WorkshopStore>((set, get) => ({
  activeTab: "Souls",
  setActiveTab: (activeTab) => set({ activeTab }),
  souls: [],
  soulVersions: {},
  soulVersionBusy: {},
  soulVersionErrors: {},
  soulModelBusy: {},
  soulModelErrors: {},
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

  loadSoulVersions: async (soulId) => {
    const existing = pendingSoulVersionLoads.get(soulId);
    if (existing) return existing;
    const task = (async () => {
      try {
        const versions = await soulListVersions(soulId);
        set((state) => ({
          soulVersions: { ...state.soulVersions, [soulId]: versions },
          soulVersionErrors: { ...state.soulVersionErrors, [soulId]: null },
        }));
      } catch (error) {
        set((state) => ({
          soulVersionErrors: { ...state.soulVersionErrors, [soulId]: errorText(error) },
        }));
      }
    })().finally(() => pendingSoulVersionLoads.delete(soulId));
    pendingSoulVersionLoads.set(soulId, task);
    return task;
  },

  activateSoulVersionFromCard: async (soulId, version) => {
    const state = get();
    if (state.soulVersionBusy[soulId]) return false;
    if (state.editor?.soulId === soulId) {
      set((current) => ({ soulVersionErrors: {
        ...current.soulVersionErrors,
        [soulId]: "Close the Soul editor before changing its active version here.",
      } }));
      return false;
    }
    const versions = state.soulVersions[soulId];
    if (!versions?.versions.some((candidate) => candidate.id === version)) return false;
    if (state.souls.find((soul) => soul.id === soulId)?.activeVersion === version) return true;
    set((current) => ({
      soulVersionBusy: { ...current.soulVersionBusy, [soulId]: true },
      soulVersionErrors: { ...current.soulVersionErrors, [soulId]: null },
    }));
    try {
      const updated = await soulActivateVersion(soulId, version);
      const activeName = updated.versions.find((candidate) => candidate.id === updated.activeVersion)?.name ?? updated.activeVersion;
      set((current) => ({
        souls: current.souls.map((soul) => soul.id === soulId
          ? { ...soul, activeVersion: updated.activeVersion, activeVersionName: activeName }
          : soul),
        soulVersions: { ...current.soulVersions, [soulId]: updated },
        soulVersionBusy: { ...current.soulVersionBusy, [soulId]: false },
        soulVersionErrors: { ...current.soulVersionErrors, [soulId]: null },
      }));
      return true;
    } catch (error) {
      set((current) => ({
        soulVersionBusy: { ...current.soulVersionBusy, [soulId]: false },
        soulVersionErrors: { ...current.soulVersionErrors, [soulId]: errorText(error) },
      }));
      return false;
    }
  },

  openEditor: async (soulId) => {
    if (get().soulVersionBusy[soulId]) return;
    set({
      editor: {
        soulId,
        versions: [],
        activeVersion: "default",
        selectedVersion: "default",
        path: "",
        original: "",
        draft: "",
        loading: true,
        saving: false,
        error: null,
      },
    });
    try {
      const versions = await soulListVersions(soulId);
      const prompt = await soulReadVersion(soulId, versions.activeVersion);
      // The user may have closed or switched the editor while the read ran.
      if (get().editor?.soulId !== soulId) return;
      set({
        soulVersions: { ...get().soulVersions, [soulId]: versions },
        editor: {
          soulId,
          versions: versions.versions,
          activeVersion: versions.activeVersion,
          selectedVersion: versions.activeVersion,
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
          versions: [],
          activeVersion: "default",
          selectedVersion: "default",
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

  selectVersion: async (version) => {
    const editor = get().editor;
    if (!editor || editor.saving || editor.loading || editor.selectedVersion === version) return;
    if (editor.draft !== editor.original) {
      set({ editor: { ...editor, error: "Save or discard edits before switching versions." } });
      return;
    }
    if (!editor.versions.some((item) => item.id === version)) return;
    set({ editor: { ...editor, selectedVersion: version, loading: true, error: null } });
    try {
      const prompt = await soulReadVersion(editor.soulId, version);
      const current = get().editor;
      if (current?.soulId !== editor.soulId || current.selectedVersion !== version) return;
      set({ editor: { ...current, path: prompt.path, original: prompt.content, draft: prompt.content, loading: false, error: null } });
    } catch (error) {
      const current = get().editor;
      if (current?.soulId === editor.soulId && current.selectedVersion === version) {
        set({ editor: { ...current, selectedVersion: editor.selectedVersion, loading: false, error: errorText(error) } });
      }
    }
  },

  createVersion: async (name) => {
    const editor = get().editor;
    if (!editor || editor.loading || editor.saving || !name.trim() || !editor.draft.trim()) return false;
    set({ editor: { ...editor, saving: true, error: null } });
    try {
      const updated = await soulCreateVersion(editor.soulId, name, editor.draft);
      const created = updated.versions[updated.versions.length - 1];
      const saved = await soulReadVersion(editor.soulId, created.id);
      const current = get().editor;
      if (current?.soulId === editor.soulId) {
        set({ soulVersions: { ...get().soulVersions, [editor.soulId]: updated }, editor: { ...current, versions: updated.versions, selectedVersion: created.id,
          activeVersion: updated.activeVersion, original: saved.content, draft: saved.content,
          path: saved.path, saving: false, error: null } });
      }
      return true;
    } catch (error) {
      const current = get().editor;
      if (current?.soulId === editor.soulId) set({ editor: { ...current, saving: false, error: errorText(error) } });
      return false;
    }
  },

  activateVersion: async () => {
    const editor = get().editor;
    if (!editor || editor.loading || editor.saving || editor.draft !== editor.original) return false;
    set({ editor: { ...editor, saving: true, error: null } });
    try {
      const updated = await soulActivateVersion(editor.soulId, editor.selectedVersion);
      const souls = await soulList();
      const current = get().editor;
      set({ souls, soulVersions: { ...get().soulVersions, [editor.soulId]: updated }, editor: current?.soulId === editor.soulId
        ? { ...current, activeVersion: updated.activeVersion, versions: updated.versions, saving: false, error: null }
        : current });
      return true;
    } catch (error) {
      const current = get().editor;
      if (current?.soulId === editor.soulId) set({ editor: { ...current, saving: false, error: errorText(error) } });
      return false;
    }
  },

  saveEditor: async () => {
    const editor = get().editor;
    if (!editor || editor.saving || editor.loading) return false;
    set({ editor: { ...editor, saving: true, error: null } });
    try {
      const saved = await soulSaveVersion(editor.soulId, editor.selectedVersion, editor.draft);
      const current = get().editor;
      if (current?.soulId !== editor.soulId || current.selectedVersion !== editor.selectedVersion) return true;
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
    set({
      lastError: null,
      souls: get().souls.map((soul) => (soul.id === soulId ? { ...soul, tools } : soul)),
    });
    const previous = pendingToolSaves.get(soulId) ?? Promise.resolve();
    const task = previous.catch(() => {}).then(async () => {
      const patch: SoulManifestPatch = { tools };
      const updated = await soulSaveManifest(soulId, patch);
      if (pendingToolSaves.get(soulId) === task) {
        set({ souls: get().souls.map((soul) => (soul.id === soulId ? updated : soul)) });
      }
    }).catch(async (error) => {
      if (pendingToolSaves.get(soulId) === task) {
        try {
          const souls = await soulList();
          if (pendingToolSaves.get(soulId) === task) {
            set({ souls, lastError: errorText(error) });
          }
        } catch {
          if (pendingToolSaves.get(soulId) === task) {
            set({ lastError: errorText(error) });
          }
        }
      }
    }).finally(() => {
      if (pendingToolSaves.get(soulId) === task) pendingToolSaves.delete(soulId);
    });
    pendingToolSaves.set(soulId, task);
    await task;
  },

  setSoulEnabled: async (soulId, enabled) => {
    try {
      const updated = await soulSetEnabled(soulId, enabled);
      set({ souls: get().souls.map((soul) => (soul.id === soulId ? updated : soul)) });
    } catch (error) {
      set({ lastError: errorText(error) });
    }
  },

  setSoulModelPreferences: async (soulId, preferences) => {
    if (get().soulModelBusy[soulId]) return false;
    set((state) => ({
      soulModelBusy: { ...state.soulModelBusy, [soulId]: true },
      soulModelErrors: { ...state.soulModelErrors, [soulId]: null },
    }));
    try {
      const updated = await soulSetModelPreferences(soulId, preferences);
      // The backend's persisted SoulView is authoritative. Never replace the
      // displayed preference list until the write actually succeeds.
      set((state) => ({
        souls: state.souls.map((soul) => soul.id === soulId ? updated : soul),
        soulModelBusy: { ...state.soulModelBusy, [soulId]: false },
        soulModelErrors: { ...state.soulModelErrors, [soulId]: null },
      }));
      return true;
    } catch (error) {
      set((state) => ({
        soulModelBusy: { ...state.soulModelBusy, [soulId]: false },
        soulModelErrors: { ...state.soulModelErrors, [soulId]: errorText(error) },
      }));
      return false;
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

  createSkill: async (name, description, instructions) => {
    try {
      const created = await skillsCreate({ name, description, instructions });
      set({ lastError: null });
      set({ skills: await skillsList() });
      return created;
    } catch (error) {
      set({ lastError: errorText(error) });
      return null;
    }
  },
  readSkill: async (id) => skillsReadForEdit(id),
  updateSkill: async (id, content, expectedContent) => {
    const saved = await skillsUpdate({ id, content, expectedContent });
    set({ skills: await skillsList(), lastError: null });
    return saved;
  },
}));
