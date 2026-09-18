import { create } from "zustand";
import { favoriteAliases, type CanonicalModel } from "../models/modelCatalog";

interface FavoritesStore {
  favorites: Set<string>;
  toggle: (id: string) => void;
  toggleModel: (model: CanonicalModel) => void;
  isFavorite: (id: string) => boolean;
  isModelFavorite: (model: CanonicalModel) => boolean;
}

const STORAGE_KEY = "cd_model_favorites";

function loadFavorites(): Set<string> {
  try {
    const raw = localStorage.getItem(STORAGE_KEY);
    return new Set(raw ? (JSON.parse(raw) as string[]) : []);
  } catch {
    return new Set();
  }
}

function saveFavorites(s: Set<string>) {
  localStorage.setItem(STORAGE_KEY, JSON.stringify([...s]));
}

export const useFavoritesStore = create<FavoritesStore>((set, get) => ({
  favorites: loadFavorites(),
  toggle: (id) => {
    const next = new Set(get().favorites);
    if (next.has(id)) next.delete(id);
    else next.add(id);
    saveFavorites(next);
    set({ favorites: next });
  },
  toggleModel: (model) => {
    const aliases = favoriteAliases(model);
    const next = new Set(get().favorites);
    const shouldRemove = aliases.some((alias) => next.has(alias));
    for (const alias of aliases) next.delete(alias);
    if (!shouldRemove) next.add(model.key);
    saveFavorites(next);
    set({ favorites: next });
  },
  isFavorite: (id) => get().favorites.has(id),
  isModelFavorite: (model) => favoriteAliases(model).some((alias) => get().favorites.has(alias)),
}));
