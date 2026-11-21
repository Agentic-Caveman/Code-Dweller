import { beforeEach, expect, mock, test } from "bun:test";

const ipc = await import("../ipc/codeMode");
const calls: Array<{ kind: "workspace" | "output"; path: string; session: string | null }> = [];
let denyOutput = false;
mock.module("../ipc/codeMode", () => ({
  ...ipc,
  codeModeReadWorkspaceFile: async (path: string, session: string | null) => {
    calls.push({ kind: "workspace", path, session });
    throw new Error("Just Chatting has no project root");
  },
  codeModeReadOutputArtifact: async (path: string, session: string) => {
    calls.push({ kind: "output", path, session });
    if (denyOutput) throw { message: "artifact is outside this session's authorized project" };
    return { path, content: "# Auralis\n\n# Bronthea\n\n# Cindervale", tooLarge: false, readOnly: true };
  },
}));

const { createCodeModeStore } = await import("./codeModeStore");
const { usePlanArtifactStore } = await import("./planArtifactStore");
const SESSION = "sess-just-chatting-file";
const REPORT = "E:/sample_project/the_cave/reload_recovery_test/planets_combined.md";

function registerReport(sessionId: string) {
  usePlanArtifactStore.getState().recordWriteEvent(sessionId, {
    type: "toolExecuted",
    toolName: "write_file",
    ok: true,
    output: { path: REPORT, existed: false },
  } as never);
  usePlanArtifactStore.getState().recognizeAnswerDeliverables(
    sessionId, "[Report](the_cave/reload_recovery_test/planets_combined.md)",
    "presented_created_documents",
  );
}

beforeEach(() => {
  calls.length = 0;
  denyOutput = false;
  usePlanArtifactStore.setState({ projections: {}, activeProjectionBySession: {} });
});

test("Just Chatting Files uses authorized artifact reader for a registered Markdown document", async () => {
  registerReport(SESSION);
  const store = createCodeModeStore(SESSION);
  expect(store.getState().workspaceRoot).toBeNull();
  await store.getState().selectFile(REPORT);
  expect(calls).toEqual([
    { kind: "workspace", path: REPORT, session: SESSION },
    { kind: "output", path: REPORT, session: SESSION },
  ]);
  expect(store.getState().activeFileContent).toContain("# Bronthea");
  expect(store.getState().lastError).toBeNull();
});

test("the backend's artifact ownership rejection is visible instead of a blank pane", async () => {
  registerReport(SESSION);
  denyOutput = true;
  const store = createCodeModeStore(SESSION);
  await store.getState().selectFile(REPORT);
  expect(store.getState().activeFileContent).toBe("");
  expect(store.getState().lastError).toContain("outside this session's authorized project");
});

test("a foreign session cannot read another session's registered report", async () => {
  registerReport("another-session");
  const store = createCodeModeStore(SESSION);
  await store.getState().selectFile(REPORT);
  expect(calls.filter((call) => call.kind === "output")).toEqual([]);
  expect(store.getState().lastError).toContain("no project root");
});

test("a path mentioned in model prose without successful write evidence cannot gain fallback read access", async () => {
  usePlanArtifactStore.getState().recognizeAnswerDeliverables(
    SESSION, "See " + REPORT + " for the report.", "presented_created_documents",
  );
  const store = createCodeModeStore(SESSION);
  await store.getState().selectFile(REPORT);
  expect(calls.filter((call) => call.kind === "output")).toEqual([]);
  expect(store.getState().lastError).toContain("no project root");
});
