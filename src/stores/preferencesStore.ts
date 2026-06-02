import { create } from "zustand";
import { getPreferences, setPreferences, type AppPreferences, type PreferencePatch } from "../ipc/boot";

interface PreferencesStore {
  preferences: AppPreferences | null;
  loaded: boolean;
  error: string | null;
  loadPreferences: () => Promise<AppPreferences>;
  updatePreferences: (patch: PreferencePatch) => Promise<AppPreferences>;
  completeFirstRun: () => Promise<AppPreferences>;
}

export const usePreferencesStore = create<PreferencesStore>((set) => ({
  preferences: null,
  loaded: false,
  error: null,

  loadPreferences: async () => {
    const preferences = await getPreferences();
    set({ preferences, loaded: true, error: null });
    return preferences;
  },

  updatePreferences: async (patch) => {
    const preferences = await setPreferences(patch);
    set({ preferences, loaded: true, error: null });
    return preferences;
  },

  completeFirstRun: async () => {
    const preferences = await setPreferences({ firstRun: false });
    set({ preferences, loaded: true, error: null });
    return preferences;
  },
}));
