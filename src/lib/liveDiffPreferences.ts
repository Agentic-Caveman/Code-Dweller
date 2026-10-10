export type LiveDiffLayoutPreference = "unified" | "split";

const LAYOUT_KEY = "cd_live_diff_layout";
const WRAP_KEY = "cd_live_diff_wrap";

type PreferenceStorage = Pick<Storage, "getItem" | "setItem">;

function browserStorage(): PreferenceStorage | null {
  try {
    return globalThis.localStorage ?? null;
  } catch {
    return null;
  }
}

export function readLiveDiffLayout(storage: PreferenceStorage | null = browserStorage()): LiveDiffLayoutPreference {
  try {
    return storage?.getItem(LAYOUT_KEY) === "split" ? "split" : "unified";
  } catch {
    return "unified";
  }
}

export function writeLiveDiffLayout(
  value: LiveDiffLayoutPreference,
  storage: PreferenceStorage | null = browserStorage(),
): void {
  try {
    storage?.setItem(LAYOUT_KEY, value);
  } catch {
    // A full or unavailable localStorage must never break diff review.
  }
}

export function readLiveDiffWrap(storage: PreferenceStorage | null = browserStorage()): boolean {
  try {
    return storage?.getItem(WRAP_KEY) === "wrap";
  } catch {
    return false;
  }
}

export function writeLiveDiffWrap(wrap: boolean, storage: PreferenceStorage | null = browserStorage()): void {
  try {
    storage?.setItem(WRAP_KEY, wrap ? "wrap" : "nowrap");
  } catch {
    // A full or unavailable localStorage must never break diff review.
  }
}
