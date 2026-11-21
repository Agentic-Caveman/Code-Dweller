import { create } from "zustand";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import {
  extensionsExpandCommand,
  extensionsSetEnabled,
  extensionsSkillInvoke,
  extensionsSnapshot,
  EXTENSIONS_CHANGED_EVENT,
  type ExtensionEntry,
  type ExtensionRegistrySnapshot,
  type ExtensionSkillInvocation,
} from "../ipc/extensions";

export interface StagedExtensionReference {
  id: string;
  kind: "skill" | "command";
  namespace: string;
  name: string;
  tokenText: string;
  digest: string;
  registryRevision: number;
  invocationId?: string;
  start: number;
  end: number;
}

export function replaceStagedExtensionRange(
  draft: string,
  invocations: StagedExtensionReference[],
  tokenStart: number,
  tokenEnd: number,
  replacement: string,
): { text: string; caret: number; invocations: StagedExtensionReference[] } {
  const start = Math.max(0, Math.min(tokenStart, draft.length));
  const end = Math.max(start, Math.min(tokenEnd, draft.length));
  const text = `${draft.slice(0, start)}${replacement}${draft.slice(end)}`;
  const delta = replacement.length - (end - start);
  const retained = invocations.flatMap((reference) => {
    if (reference.end <= start) return [reference];
    if (reference.start >= end) {
      return [{ ...reference, start: reference.start + delta, end: reference.end + delta }];
    }
    return [];
  });
  return {
    text,
    caret: start + replacement.length,
    invocations: retained.sort((left, right) => left.start - right.start),
  };
}

export function insertStagedExtensionToken(
  draft: string,
  invocations: StagedExtensionReference[],
  tokenStart: number,
  tokenEnd: number,
  selected: Omit<StagedExtensionReference, "start" | "end">,
): { text: string; caret: number; invocations: StagedExtensionReference[] } {
  const start = Math.max(0, Math.min(tokenStart, draft.length));
  const end = Math.max(start, Math.min(tokenEnd, draft.length));
  const suffix = draft.slice(end);
  const spacer = suffix.length === 0 || !/^\s/.test(suffix) ? " " : "";
  const inserted = `${selected.tokenText}${spacer}`;
  const result = replaceStagedExtensionRange(draft, invocations, start, end, inserted);
  return {
    ...result,
    invocations: [...result.invocations, { ...selected, start, end: start + selected.tokenText.length }]
      .sort((left, right) => left.start - right.start),
  };
}

const STAGED_STORAGE_KEY = "cd_extension_staged_refs";

function validReference(value: unknown): value is StagedExtensionReference {
  if (!value || typeof value !== "object") return false;
  const record = value as Record<string, unknown>;
  return (
    typeof record.id === "string" &&
    (record.kind === "skill" || record.kind === "command") &&
    typeof record.namespace === "string" &&
    typeof record.name === "string" &&
    typeof record.tokenText === "string" &&
    typeof record.digest === "string" &&
    typeof record.registryRevision === "number" &&
    (record.invocationId === undefined || typeof record.invocationId === "string") &&
    Number.isInteger(record.start) &&
    Number.isInteger(record.end)
  );
}

function loadStagedReferences(): Record<string, StagedExtensionReference[]> {
  try {
    const raw = globalThis.localStorage?.getItem(STAGED_STORAGE_KEY);
    if (!raw) return {};
    const parsed: unknown = JSON.parse(raw);
    if (!parsed || typeof parsed !== "object" || Array.isArray(parsed)) return {};
    return Object.fromEntries(
      Object.entries(parsed).flatMap(([key, value]) =>
        Array.isArray(value) ? [[key, value.filter(validReference)]] : [],
      ),
    );
  } catch {
    return {};
  }
}

function persistStagedReferences(value: Record<string, StagedExtensionReference[]>) {
  try {
    globalThis.localStorage?.setItem(STAGED_STORAGE_KEY, JSON.stringify(value));
  } catch {
    // A full or unavailable localStorage must not break the composer.
  }
}

function isSnapshot(value: unknown): value is ExtensionRegistrySnapshot {
  if (!value || typeof value !== "object") return false;
  const record = value as Record<string, unknown>;
  return typeof record.registryRevision === "number" && Array.isArray(record.entries);
}

function entryForReference(
  snapshot: ExtensionRegistrySnapshot,
  reference: StagedExtensionReference,
): ExtensionEntry {
  const entry = snapshot.entries.find((item) => item.id === reference.id && item.kind === reference.kind);
  if (!entry) throw new Error(`${reference.tokenText} is no longer in the extension registry. Remove it and select it again.`);
  if (entry.digest !== reference.digest) {
    throw new Error(`${reference.tokenText} changed after it was selected. Remove it and select it again.`);
  }
  if (!entry.valid || !entry.enabled) {
    throw new Error(`${reference.tokenText} is ${entry.valid ? "disabled" : "invalid"}; enable or repair it before sending.`);
  }
  return entry;
}

const invocationRequests = new Map<string, Promise<ExtensionSkillInvocation>>();
let refreshRequest: Promise<ExtensionRegistrySnapshot> | null = null;
let eventRegistration: Promise<UnlistenFn> | null = null;

interface ExtensionsState {
  snapshot: ExtensionRegistrySnapshot | null;
  loading: boolean;
  error: string | null;
  stagedByDraft: Record<string, StagedExtensionReference[]>;
  start: () => Promise<void>;
  refresh: () => Promise<ExtensionRegistrySnapshot>;
  setEnabled: (id: string, enabled: boolean) => Promise<void>;
  expandCommand: (reference: StagedExtensionReference, args: string) => Promise<{ expanded: string; skills: string[] }>;
  invokeSkill: (reference: StagedExtensionReference, args: string, sessionId: string) => Promise<ExtensionSkillInvocation>;
  forgetInvocation: (invocationId: string) => void;
  setStaged: (draftKey: string, references: StagedExtensionReference[]) => void;
  clearStaged: (draftKey: string) => void;
}

export const useExtensionsStore = create<ExtensionsState>((set, get) => ({
  snapshot: null,
  loading: false,
  error: null,
  stagedByDraft: loadStagedReferences(),

  start: async () => {
    if (!eventRegistration) {
      eventRegistration = listen<unknown>(EXTENSIONS_CHANGED_EVENT, (event) => {
        const payload = event.payload;
        if (!isSnapshot(payload)) {
          set({ snapshot: null, loading: true });
          void get().refresh().catch(() => undefined);
          return;
        }
        set((state) => state.snapshot && state.snapshot.registryRevision > payload.registryRevision
          ? state
          : { snapshot: payload, loading: false, error: null });
      }).catch((error: unknown) => {
        eventRegistration = null;
        set({ error: error instanceof Error ? error.message : String(error) });
        throw error;
      });
    }
    await eventRegistration.catch(() => undefined);
    if (!get().snapshot) await get().refresh();
  },

  refresh: async () => {
    if (refreshRequest) return refreshRequest;
    set({ loading: true, error: null });
    const request = extensionsSnapshot().then((snapshot) => {
      set((state) => state.snapshot && state.snapshot.registryRevision > snapshot.registryRevision
        ? { loading: false }
        : { snapshot, loading: false, error: null });
      return snapshot;
    }).catch((error: unknown) => {
      set({ loading: false, error: error instanceof Error ? error.message : String(error) });
      throw error;
    }).finally(() => {
      if (refreshRequest === request) refreshRequest = null;
    });
    refreshRequest = request;
    return request;
  },

  setEnabled: async (id, enabled) => {
    const snapshot = await extensionsSetEnabled(id, enabled);
    set({ snapshot, error: null });
  },

  expandCommand: async (reference, args) => {
    if (reference.kind !== "command") throw new Error("Only command entries can be expanded.");
    const current = get().snapshot ?? await get().refresh();
    entryForReference(current, reference);
    const result = await extensionsExpandCommand(reference.id, args);
    const fresh = await extensionsSnapshot();
    set((state) => state.snapshot && state.snapshot.registryRevision > fresh.registryRevision
      ? state
      : { snapshot: fresh, loading: false, error: null });
    entryForReference(fresh, reference);
    if (result.id !== reference.id) throw new Error("The command changed while it was expanding. Select it again.");
    return { expanded: result.expanded, skills: result.skills };
  },

  invokeSkill: (reference, args, sessionId) => {
    if (reference.kind !== "skill") return Promise.reject(new Error("Only skill entries can be invoked."));
    if (!reference.invocationId) return Promise.reject(new Error("The selected skill has no invocation identity. Select it again."));
    const existing = invocationRequests.get(reference.invocationId);
    if (existing) return existing;
    const request = (async () => {
      const current = get().snapshot ?? await get().refresh();
      entryForReference(current, reference);
      const result = await extensionsSkillInvoke({
        id: reference.id,
        args,
        sessionId,
        invocationId: reference.invocationId,
      });
      if (result.id !== reference.id || result.digest !== reference.digest) {
        throw new Error(`${reference.tokenText} changed while it was loading. Remove it and select it again.`);
      }
      return result;
    })();
    invocationRequests.set(reference.invocationId, request);
    return request;
  },

  forgetInvocation: (invocationId) => invocationRequests.delete(invocationId),

  setStaged: (draftKey, references) => {
    const stagedByDraft = { ...get().stagedByDraft };
    const valid = references.filter(validReference).sort((left, right) => left.start - right.start);
    if (valid.length) stagedByDraft[draftKey] = valid;
    else delete stagedByDraft[draftKey];
    const keys = Object.keys(stagedByDraft);
    for (const key of keys.slice(0, Math.max(0, keys.length - 50))) delete stagedByDraft[key];
    set({ stagedByDraft });
    persistStagedReferences(stagedByDraft);
  },

  clearStaged: (draftKey) => {
    if (!(draftKey in get().stagedByDraft)) return;
    const stagedByDraft = { ...get().stagedByDraft };
    delete stagedByDraft[draftKey];
    set({ stagedByDraft });
    persistStagedReferences(stagedByDraft);
  },
}));
