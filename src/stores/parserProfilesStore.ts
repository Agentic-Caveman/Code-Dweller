import { create } from "zustand";
import {
  parserProfilesGet,
  parserProfilesList,
  parserProfilesReset,
  parserProfilesQualifyReplay,
  parserProfilesSetEnabled,
  type ParserProfile,
} from "../ipc/parserProfiles";

function errorText(error: unknown) {
  if (error instanceof Error) return error.message;
  return String(error);
}

interface ParserProfilesStore {
  profiles: ParserProfile[];
  selectedProfileKey: string | null;
  detail: ParserProfile | null;
  storePath: string | null;
  loading: boolean;
  error: string | null;
  load: () => Promise<void>;
  select: (profileKey: string | null) => Promise<void>;
  setEnabled: (profileKey: string, enabled: boolean) => Promise<void>;
  reset: (profileKey: string) => Promise<void>;
  qualifyReplay: (profileKey: string) => Promise<void>;
}

export const useParserProfilesStore = create<ParserProfilesStore>((set, get) => ({
  profiles: [],
  selectedProfileKey: null,
  detail: null,
  storePath: null,
  loading: false,
  error: null,
  load: async () => {
    set({ loading: true, error: null });
    try {
      const result = await parserProfilesList();
      const currentKey = get().selectedProfileKey;
      const selectedProfileKey = result.profiles.some((profile) => profile.profileKey === currentKey)
        ? currentKey
        : result.profiles[0]?.profileKey ?? null;
      set({
        profiles: result.profiles,
        storePath: result.storePath,
        selectedProfileKey,
        loading: false,
      });
      if (selectedProfileKey) await get().select(selectedProfileKey);
      else set({ detail: null });
    } catch (error) {
      set({ loading: false, error: errorText(error) });
    }
  },
  select: async (profileKey) => {
    set((state) => ({ selectedProfileKey: profileKey, detail: state.detail?.profileKey === profileKey ? state.detail : null }));
    if (!profileKey) {
      set({ detail: null });
      return;
    }
    try {
      const detail = await parserProfilesGet(profileKey);
      if (get().selectedProfileKey === profileKey) set({ detail, error: null });
    } catch (error) {
      set({ error: errorText(error) });
    }
  },
  setEnabled: async (profileKey, enabled) => {
    try {
      const profile = await parserProfilesSetEnabled(profileKey, enabled);
      if (get().selectedProfileKey === profileKey) set({ detail: profile, error: null });
      await get().load();
    } catch (error) {
      set({ error: errorText(error) });
    }
  },
  reset: async (profileKey) => {
    try {
      await parserProfilesReset(profileKey);
      if (get().selectedProfileKey === profileKey) {
        set({ selectedProfileKey: null, detail: null, error: null });
      }
      await get().load();
    } catch (error) {
      set({ error: errorText(error) });
    }
  },
  qualifyReplay: async (profileKey) => {
    set({ loading: true, error: null });
    try {
      const profile = await parserProfilesQualifyReplay(profileKey);
      if (get().selectedProfileKey === profileKey) set({ detail: profile });
      await get().load();
    } catch (error) {
      if (get().selectedProfileKey === profileKey) set({ error: errorText(error) });
    } finally {
      set({ loading: false });
    }
  },
}));
