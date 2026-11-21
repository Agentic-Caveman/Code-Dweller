import { beforeEach, expect, mock, test } from "bun:test";

const calls: Array<{ command: string; args?: unknown }> = [];
const snapshot = { registryRevision: 9, entries: [], plugins: {} };
const invocation = {
  id: "quality:checklist",
  registryRevision: 9,
  origin: "plugin",
  version: "1.0.0",
  digest: "sha256:abc",
  content: "Check the changed files.",
  args: "src/App.tsx",
  supportingFiles: ["references/style.md"],
};
const expansion = {
  id: "quality:review",
  expanded: "Review src/App.tsx carefully.",
  skills: ["quality:checklist"],
  registryRevision: 9,
};

mock.module("../diagnostics/transitionInstrumentation", () => ({
  invoke: async (command: string, args?: unknown) => {
    calls.push({ command, args });
    if (command === "extensions_snapshot" || command === "extensions_set_enabled") return snapshot;
    if (command === "extensions_skill_invoke") return invocation;
    if (command === "extensions_expand_command") return expansion;
    throw new Error(`Unexpected command ${command}`);
  },
}));

const {
  extensionsExpandCommand,
  extensionsSetEnabled,
  extensionsSkillInvoke,
  extensionsSnapshot,
} = await import("./extensions");

beforeEach(() => calls.splice(0));

test("extensions IPC uses the registry's stable command and payload shapes", async () => {
  expect(await extensionsSnapshot()).toEqual(snapshot);
  expect(await extensionsExpandCommand("quality:review", "src/App.tsx")).toEqual(expansion);
  expect(await extensionsSetEnabled("quality:checklist", false)).toEqual(snapshot);
  expect(calls).toEqual([
    { command: "extensions_snapshot", args: undefined },
    { command: "extensions_expand_command", args: { id: "quality:review", args: "src/App.tsx" } },
    { command: "extensions_set_enabled", args: { id: "quality:checklist", enabled: false } },
  ]);
});

test("only the explicit composer IPC marks a selected skill explicit", async () => {
  const result = await extensionsSkillInvoke({
    id: "quality:checklist",
    args: "src/App.tsx",
    sessionId: "session-1",
    invocationId: "selection-1",
  });

  expect(result).toEqual(invocation);
  expect(calls).toEqual([{
    command: "extensions_skill_invoke",
    args: {
      input: {
        id: "quality:checklist",
        args: "src/App.tsx",
        sessionId: "session-1",
        invocationId: "selection-1",
        explicit: true,
      },
    },
  }]);
});
