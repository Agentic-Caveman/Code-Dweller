import { create } from "zustand";

/** COMPOSER-DRAFT-001: the composer's unsent text used to live in ChatBubble's
 *  local state, so it died on every view switch (App.tsx unmounts ChatSurface
 *  when activeView leaves "chat") and on every session switch and restart.
 *  Drafts are keyed by session so switching sessions swaps drafts instead of
 *  destroying them, and persisted so a restart restores what was being typed.
 *
 *  Only staged slash command names are persisted — definitions (including
 *  dynamic skill entries) are rebuilt at runtime, so a stored object could
 *  outlive its definition. Unresolvable names degrade to "no staged command"
 *  with the free-text draft intact. */
export interface ComposerDraft {
  text: string;
  commandNames: string[];
}

/** Draft key for a chat that has no persisted session yet. Sends clear the
 *  draft before calling ensureSession(), so on that path this bucket is already
 *  empty by the time a real ID exists. Anything else that creates the session
 *  mid-typing (changing the reasoning effort, which persists against a session)
 *  leaves typing here while the composer's key flips to the new ID, so
 *  ensureSession hands the bucket over via adoptNewSessionDraft. */
export const NEW_SESSION_DRAFT_KEY = "__new__";

// Multiple empty chat surfaces have no session ID yet. The historical __new__
// bucket was shared by every surface, so pasting into one blank chat displayed
// the same text in another. Keep each surface's pre-session bucket distinct,
// while retaining the legacy key for callers without a bound UI surface.
const newDraftKeys = new WeakMap<object, string>();
export function registerComposerDraftSurface(store: object, surfaceId: string): void {
  newDraftKeys.set(store, `${NEW_SESSION_DRAFT_KEY}:${surfaceId}`);
}
export function newSessionDraftKeyForStore(store: object): string {
  return newDraftKeys.get(store) ?? NEW_SESSION_DRAFT_KEY;
}

const STORAGE_KEY = "cd_composer_drafts";
/** Bounds the persisted payload. Oldest-touched keys are evicted first. */
const MAX_DRAFTS = 50;
const FLUSH_DELAY_MS = 250;

const EMPTY_DRAFT: ComposerDraft = { text: "", commandNames: [] };

interface PersistedShape {
  order: string[];
  drafts: Record<string, ComposerDraft>;
}

interface ComposerDraftStore {
  drafts: Record<string, ComposerDraft>;
  /** Most-recently-touched last. Drives eviction. */
  order: string[];
  draftFor: (key: string) => ComposerDraft;
  setDraftText: (key: string, text: string) => void;
  /** Return queued text to its original composer without destroying a newer draft. */
  restoreQueuedText: (key: string, queuedText: string) => void;
  setStagedCommandNames: (key: string, commandNames: string[]) => void;
  clearDraft: (key: string) => void;
  /** Re-key the pre-session bucket onto the session that was just created, so
   *  unsent typing survives session creation. No-op when there is nothing to
   *  carry, or when the new session already has a draft of its own. */
  adoptNewSessionDraft: (sessionId: string, fromKey?: string) => void;
  /** Persist immediately, bypassing the debounce (unload, visibility change). */
  flush: () => void;
}

function readDraft(value: unknown): ComposerDraft | null {
  if (typeof value !== "object" || value === null) return null;
  const record = value as Record<string, unknown>;
  if (typeof record.text !== "string") return null;
  const commandNames = Array.isArray(record.commandNames)
    ? record.commandNames.filter((name): name is string => typeof name === "string")
    : typeof record.commandName === "string" ? [record.commandName] : [];
  return { text: record.text, commandNames };
}

function load(): PersistedShape {
  try {
    const raw = globalThis.localStorage?.getItem(STORAGE_KEY);
    if (!raw) return { order: [], drafts: {} };
    const parsed = JSON.parse(raw) as Record<string, unknown>;
    const drafts: Record<string, ComposerDraft> = {};
    const source = parsed.drafts;
    if (typeof source === "object" && source !== null) {
      for (const [key, value] of Object.entries(source)) {
        const draft = readDraft(value);
        if (draft) drafts[key] = draft;
      }
    }
    const order = Array.isArray(parsed.order)
      ? parsed.order.filter((key): key is string => typeof key === "string" && key in drafts)
      : Object.keys(drafts);
    return { order, drafts };
  } catch {
    return { order: [], drafts: {} };
  }
}

let flushTimer: ReturnType<typeof setTimeout> | null = null;

function persist(state: PersistedShape) {
  try {
    globalThis.localStorage?.setItem(STORAGE_KEY, JSON.stringify(state));
  } catch {
    // A full or unavailable localStorage must never break typing.
  }
}

/** Typing writes on every keystroke, so persistence is debounced to keep the
 *  synchronous localStorage write off the per-character path. */
function schedulePersist(state: PersistedShape) {
  if (flushTimer) clearTimeout(flushTimer);
  flushTimer = setTimeout(() => {
    flushTimer = null;
    persist(state);
  }, FLUSH_DELAY_MS);
}

/** An empty draft is absence, not content — it is dropped rather than stored so
 *  cleared composers do not accumulate keys. */
function commit(
  state: Pick<ComposerDraftStore, "drafts" | "order">,
  key: string,
  next: ComposerDraft,
): PersistedShape {
  const drafts = { ...state.drafts };
  let order = state.order.filter((item) => item !== key);
  if (next.text === "" && next.commandNames.length === 0) {
    delete drafts[key];
  } else {
    drafts[key] = next;
    order = [...order, key];
    while (order.length > MAX_DRAFTS) {
      const evicted = order.shift();
      if (evicted !== undefined) delete drafts[evicted];
    }
  }
  return { order, drafts };
}

const initial = load();

export const useComposerDraftStore = create<ComposerDraftStore>((set, get) => ({
  drafts: initial.drafts,
  order: initial.order,

  draftFor: (key) => get().drafts[key] ?? EMPTY_DRAFT,

  setDraftText: (key, text) => {
    const current = get().draftFor(key);
    if (current.text === text) return;
    const next = commit(get(), key, { ...current, text });
    set(next);
    schedulePersist(next);
  },

  restoreQueuedText: (key, queuedText) => {
    const current = get().draftFor(key);
    // The withdrawn message precedes anything written while it waited.
    // Keep the existing staged slash chips in their selected order.
    const text = [queuedText, current.text].filter((value) => value.length > 0).join("\n\n");
    const next = commit(get(), key, { ...current, text });
    set(next);
    schedulePersist(next);
  },

  setStagedCommandNames: (key, commandNames) => {
    const current = get().draftFor(key);
    if (current.commandNames.length === commandNames.length &&
        current.commandNames.every((name, index) => name === commandNames[index])) return;
    const next = commit(get(), key, { ...current, commandNames });
    set(next);
    schedulePersist(next);
  },

  clearDraft: (key) => {
    if (!(key in get().drafts)) return;
    const next = commit(get(), key, EMPTY_DRAFT);
    set(next);
    schedulePersist(next);
  },

  adoptNewSessionDraft: (sessionId, fromKey = NEW_SESSION_DRAFT_KEY) => {
    if (sessionId === fromKey) return;
    const pending = get().drafts[fromKey];
    if (!pending) return;
    if (sessionId in get().drafts) return;
    const adopted = commit(get(), sessionId, pending);
    const next = commit(adopted, fromKey, EMPTY_DRAFT);
    set(next);
    schedulePersist(next);
  },

  flush: () => {
    if (flushTimer) {
      clearTimeout(flushTimer);
      flushTimer = null;
    }
    const { order, drafts } = get();
    persist({ order, drafts });
  },
}));

// A debounced write loses the last keystrokes if the window goes away inside the
// flush window, so both teardown signals force a synchronous write.
if (typeof globalThis.addEventListener === "function") {
  globalThis.addEventListener("beforeunload", () => {
    useComposerDraftStore.getState().flush();
  });
  globalThis.addEventListener("visibilitychange", () => {
    if (globalThis.document?.visibilityState === "hidden") {
      useComposerDraftStore.getState().flush();
    }
  });
}
