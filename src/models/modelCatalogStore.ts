import { create } from "zustand";
import {
  buildCanonicalCatalog,
  type CanonicalCatalog,
  type CatalogSources,
} from "./modelCatalog";

const emptySources = (): CatalogSources => ({
  localModels: [],
  localServers: [],
  frontierProviders: [],
  subscriptionProviders: {},
  favorites: new Set(),
  confirmedSources: new Set(),
});

interface ModelCatalogStore {
  sources: CatalogSources;
  catalog: CanonicalCatalog;
  setSources: (sources: CatalogSources) => void;
  reset: () => void;
}

// Which sources have answered travels with the sources themselves
// (`confirmedSources`), rather than as a boot-wide latch the store kept. The
// latch could only say "the app has looked at something", so a subscription
// catalog that was still in flight -- or had failed -- made its favourites
// look deleted, and nothing ever un-latched to correct them.
export const useModelCatalogStore = create<ModelCatalogStore>((set) => ({
  sources: emptySources(),
  catalog: buildCanonicalCatalog(emptySources()),
  setSources: (sources) => {
    set({ sources, catalog: buildCanonicalCatalog(sources) });
  },
  reset: () => {
    const sources = emptySources();
    set({ sources, catalog: buildCanonicalCatalog(sources) });
  },
}));

export function syncModelCatalogSources(sources: CatalogSources): CanonicalCatalog {
  useModelCatalogStore.getState().setSources(sources);
  return useModelCatalogStore.getState().catalog;
}
