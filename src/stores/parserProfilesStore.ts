import { create } from "zustand";
import {
  parserProfilesGet,
  parserProfilesList,
  parserProfilesReset,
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
      const selectedProfileKey = get().selectedProfileKey ?? result.profiles[0]?.profileKey ?? null;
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
    set({ selectedProfileKey: profileKey });
    if (!profileKey) {
      set({ detail: null });
      return;
    }
    try {
      set({ detail: await parserProfilesGet(profileKey), error: null });
    } catch (error) {
      set({ error: errorText(error) });
    }
  },
  setEnabled: async (profileKey, enabled) => {
    try {
      const profile = await parserProfilesSetEnabled(profileKey, enabled);
      set({ detail: profile, error: null });
      await get().load();
    } catch (error) {
      set({ error: errorText(error) });
    }
  },
  reset: async (profileKey) => {
    try {
      await parserProfilesReset(profileKey);
      set({ selectedProfileKey: null, detail: null, error: null });
      await get().load();
    } catch (error) {
      set({ error: errorText(error) });
    }
  },
}));
