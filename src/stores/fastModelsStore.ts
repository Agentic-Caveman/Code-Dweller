import { create } from "zustand";
import { fastModeListModels, fastModeSetModel } from "../ipc/fastMode";
import type { CanonicalModel } from "../models/modelCatalog";

/**
 * Which models run fast — chosen per model, the way favourites are. Each
 * fast-capable row in the model picker carries its own ⚡. Unlike favourites
 * the set lives with the backend, because the send path reads it for runs
 * that have no UI in front of them; this store mirrors it for display.
 */
interface FastModelsStore {
  fastModels: Set<string>;
  hydrated: boolean;
  hydrate: () => Promise<void>;
  isModelFast: (model: CanonicalModel) => boolean;
  toggleModel: (model: CanonicalModel) => Promise<void>;
}

export const useFastModelsStore = create<FastModelsStore>((set, get) => ({
  fastModels: new Set(),
  hydrated: false,
  hydrate: async () => {
    try {
      set({ fastModels: new Set(await fastModeListModels()), hydrated: true });
    } catch {
      // Unreachable backend (browser dev mode): nothing is marked.
      set({ hydrated: true });
    }
  },
  isModelFast: (model) => get().fastModels.has(model.key),
  toggleModel: async (model) => {
    const enabled = !get().fastModels.has(model.key);
    // Optimistic, like the favourite star; the backend's answer replaces it.
    const next = new Set(get().fastModels);
    if (enabled) next.add(model.key);
    else next.delete(model.key);
    set({ fastModels: next });
    try {
      set({ fastModels: new Set(await fastModeSetModel(model.key, enabled)) });
    } catch {
      await get().hydrate();
    }
  },
}));
