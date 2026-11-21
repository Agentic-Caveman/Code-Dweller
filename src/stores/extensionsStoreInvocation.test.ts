import { expect, mock, test } from "bun:test";

const calls: unknown[] = [];
const changedListeners: Array<(event: { payload: unknown }) => void> = [];
const snapshot = {
  registryRevision: 4,
  entries: [{
    id: "guide",
    kind: "skill" as const,
    namespace: "user",
    origin: "user",
    ownerPluginId: null,
    sourceUri: null,
    sourceRevision: null,
    packagePath: "skills/guide/SKILL.md",
    version: null,
    enabled: true,
    valid: true,
    diagnostics: [],
    digest: "digest-4",
    registryRevision: 4,
    description: "A guide",
    disableModelInvocation: false,
    argumentHint: null,
  }],
  plugins: {},
};
const invocation = {
  id: "guide",
  registryRevision: 4,
  origin: "user",
  version: null,
  digest: "digest-4",
  content: "Use the guide.",
  args: "help",
  supportingFiles: [],
};

mock.module("../ipc/extensions", () => ({
  EXTENSIONS_CHANGED_EVENT: "extensions-changed",
  extensionsSnapshot: async () => snapshot,
  extensionsSkillInvoke: async (input: unknown) => {
    calls.push(input);
    await Promise.resolve();
    return invocation;
  },
  extensionsExpandCommand: async () => ({ id: "", expanded: "", skills: [], registryRevision: 4 }),
  extensionsSetEnabled: async () => snapshot,
}));
mock.module("@tauri-apps/api/event", () => ({
  listen: async (_event: string, handler: (event: { payload: unknown }) => void) => {
    changedListeners.push(handler);
    return () => undefined;
  },
}));

const { useExtensionsStore } = await import("./extensionsStore");

test("one staged selection reuses its in-flight skill load", async () => {
  const reference = {
    id: "guide",
    kind: "skill" as const,
    namespace: "user",
    name: "guide",
    tokenText: "$guide",
    digest: "digest-4",
    registryRevision: 4,
    invocationId: "selection-4",
    start: 0,
    end: 6,
  };

  const [first, second] = await Promise.all([
    useExtensionsStore.getState().invokeSkill(reference, "help", "session-4"),
    useExtensionsStore.getState().invokeSkill(reference, "help", "session-4"),
  ]);

  expect(first).toEqual(invocation);
  expect(second).toBe(first);
  expect(calls).toHaveLength(1);
});

test("a changed registry digest is rejected before skill IPC", async () => {
  await expect(useExtensionsStore.getState().invokeSkill({
    id: "guide",
    kind: "skill",
    namespace: "user",
    name: "guide",
    tokenText: "$guide",
    digest: "old-digest",
    registryRevision: 3,
    invocationId: "selection-stale",
    start: 0,
    end: 6,
  }, "help", "session-4")).rejects.toThrow("changed after it was selected");
  expect(calls).toHaveLength(1);
});

test("extensions-changed replaces the cached composer registry snapshot", async () => {
  await useExtensionsStore.getState().start();
  changedListeners[0]?.({ payload: { ...snapshot, registryRevision: 5 } });
  expect(useExtensionsStore.getState().snapshot?.registryRevision).toBe(5);
});
