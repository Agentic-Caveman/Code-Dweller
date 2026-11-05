import { beforeEach, expect, test, vi } from "vitest";
import { openAgentRunSource } from "./openAgentRunSource";
import type { AgentRunSource } from "../ipc/agentRuns";
import { planProjectionForSession, usePlanArtifactStore } from "../stores/planArtifactStore";
import { sessionWorkspaceHasSurface, useWorkspaceLayoutStore } from "../stores/workspaceLayoutStore";

const navigation = vi.hoisted(() => ({
  selectFile: vi.fn().mockResolvedValue(undefined),
  line: vi.fn(), tab: vi.fn(),
}));
const owner = vi.hoisted(() => ({ enabled: false }));
const hydration = vi.hoisted(() => ({ wait: vi.fn().mockResolvedValue(undefined) }));
vi.mock("../stores/chatHistoryStore", () => ({
  findChatHistoryStore: () => owner.enabled ? { getState: () => ({
    workspaceRoot: "E:/project", activeTakeoverRunId: null,
  }) } : null,
}));
vi.mock("../hooks/useWorkspaceCodeHydration", () => ({
  ensureSessionWorkspaceCodeHydration: hydration.wait,
}));
vi.mock("../ipc/agentRuns", () => ({ listAgentRuns: async () => [{ sessionId: "worker" }] }));
vi.mock("../ipc/sessions", () => ({
  sessionWorkspaceStatus: async (id: string) => ({ resolution: "assigned", assignment: {
    effectiveRoot: id === "worker" ? "E:/private/worker" : "E:/project",
  } }),
}));
vi.mock("../stores/codeModeStore", () => {
  const store = (id: string) => ({ getState: () => ({ workspaceRoot: "E:/project",
    selectFile: (path: string) => navigation.selectFile(id, path),
    requestCodeLineFocus: navigation.line, requestCodeTabFocus: navigation.tab }) });
  return { findCodeModeStore: store, codeModeStoreForSessionId: store };
});

beforeEach(() => {
  vi.clearAllMocks();
  owner.enabled = false;
  hydration.wait.mockResolvedValue(undefined);
  usePlanArtifactStore.setState({ projections: {}, activeProjectionBySession: {} });
  useWorkspaceLayoutStore.setState({ layoutsBySession: {} });
});

const reportPath = "E:/project/the_cave/2026-10-07-top-10-agent-harnesses-vs-code-dweller.md";
function registerCreatedReport() {
  usePlanArtifactStore.getState().recordWriteEvent("parent", {
    type: "toolExecuted", toolName: "write_file", ok: true,
    output: { path: "the_cave/2026-10-07-top-10-agent-harnesses-vs-code-dweller.md", existed: false },
    targetView: { path: reportPath, summary: "Write comparison report" },
  } as never);
  usePlanArtifactStore.getState().recognizeAnswerDeliverables("parent",
    "Completed [Top 10 AI Coding-Agent Harnesses vs. Code Dweller](the_cave/2026-10-07-top-10-agent-harnesses-vs-code-dweller.md)",
    "presented_created_documents");
}

test("chat's model-created markdown report selects the bottom Artifacts panel, not Files", async () => {
  registerCreatedReport();
  const openFiles = vi.fn();
  await openAgentRunSource({ sourcePath: "the_cave/2026-10-07-top-10-agent-harnesses-vs-code-dweller.md" } as AgentRunSource,
    "parent", "E:/project", openFiles);
  expect(sessionWorkspaceHasSurface("parent", "artifacts")).toBe(true);
  expect(planProjectionForSession(usePlanArtifactStore.getState(), "parent").activeArtifactKey).toBe(`file:${reportPath}`);
  expect(openFiles).not.toHaveBeenCalled();
  expect(navigation.selectFile).not.toHaveBeenCalled();
});

test("clicking a produced report reopens a closed Artifacts tab", async () => {
  registerCreatedReport();
  usePlanArtifactStore.getState().closeArtifact("parent", `file:${reportPath}`);
  await openAgentRunSource({ sourcePath: reportPath } as AgentRunSource, "parent", "E:/project", vi.fn());
  const projection = planProjectionForSession(usePlanArtifactStore.getState(), "parent");
  expect(projection.closedArtifactKeys).not.toContain(`file:${reportPath}`);
  expect(projection.activeArtifactKey).toBe(`file:${reportPath}`);
});

test("a repository citation, even with a registered report, remains in Files", async () => {
  registerCreatedReport();
  const openFiles = vi.fn();
  await openAgentRunSource({ sourcePath: "README.md:47" } as AgentRunSource, "parent", "E:/project", openFiles);
  expect(navigation.selectFile).toHaveBeenCalledWith("parent", "README.md");
  expect(navigation.line).toHaveBeenCalledWith(47);
  expect(openFiles).toHaveBeenCalledWith("parent");
});

test("the artifact's explicit Open in editor stays in Files", async () => {
  registerCreatedReport();
  const openFiles = vi.fn();
  await openAgentRunSource({ sourcePath: reportPath } as AgentRunSource,
    "parent", "E:/project", openFiles, { preferRawFile: true });
  expect(navigation.selectFile).toHaveBeenCalledWith("parent", "the_cave/2026-10-07-top-10-agent-harnesses-vs-code-dweller.md");
  expect(openFiles).toHaveBeenCalledWith("parent");
});

test("an unregistered document link never becomes a new artifact tab", async () => {
  const openFiles = vi.fn();
  await openAgentRunSource({ sourcePath: "the_cave/unrelated.md" } as AgentRunSource,
    "parent", "E:/project", openFiles);
  expect(openFiles).toHaveBeenCalledWith("parent");
  expect(sessionWorkspaceHasSurface("parent", "artifacts")).toBe(false);
});

test("an explicit line citation into a produced report still opens Files at the cited line", async () => {
  registerCreatedReport();
  const openFiles = vi.fn();
  await openAgentRunSource({ sourcePath: `${reportPath}:47` } as AgentRunSource,
    "parent", "E:/project", openFiles);
  expect(openFiles).toHaveBeenCalledWith("parent");
  expect(navigation.selectFile).toHaveBeenCalledWith("parent", "the_cave/2026-10-07-top-10-agent-harnesses-vs-code-dweller.md");
  expect(navigation.line).toHaveBeenCalledWith(47);
  expect(sessionWorkspaceHasSurface("parent", "artifacts")).toBe(false);
});

test("a different session cannot claim another session's registered report", async () => {
  registerCreatedReport();
  const openFiles = vi.fn();
  await openAgentRunSource({ sourcePath: "the_cave/2026-10-07-top-10-agent-harnesses-vs-code-dweller.md" } as AgentRunSource,
    "other", "E:/project", openFiles);
  expect(openFiles).toHaveBeenCalledWith("other");
  expect(sessionWorkspaceHasSurface("other", "artifacts")).toBe(false);
  expect(planProjectionForSession(usePlanArtifactStore.getState(), "parent").activeArtifactKey).toBe(`file:${reportPath}`);
});

test("an absolute worker citation opens in its owning workspace", async () => {
  const open = vi.fn();
  await openAgentRunSource({ sourcePath: "E:/private/worker/the_cave/audit.md:12" } as AgentRunSource,
    "parent", "E:/project", open);
  expect(open).toHaveBeenCalledWith("worker");
  expect(navigation.selectFile).toHaveBeenCalledWith("worker", "the_cave/audit.md");
  expect(navigation.line).toHaveBeenCalledWith(12);
});

test("a relative citation remains owned by the session that cited it", async () => {
  const open = vi.fn();
  await openAgentRunSource({ sourcePath: "src/main.rs" } as AgentRunSource, "parent", "E:/project", open);
  expect(open).toHaveBeenCalledWith("parent");
  expect(navigation.selectFile).toHaveBeenCalledWith("parent", "src/main.rs");
});

test("first citation click waits for Files hydration before selecting and opening its file", async () => {
  owner.enabled = true;
  let releaseHydration!: () => void;
  hydration.wait.mockReturnValueOnce(new Promise<void>((resolve) => { releaseHydration = resolve; }));
  const open = vi.fn();
  const opening = openAgentRunSource({ sourcePath: "E:/project/README.md:47" } as AgentRunSource,
    "parent", "E:/project", open);
  await vi.waitFor(() => expect(hydration.wait).toHaveBeenCalledOnce());
  expect(navigation.selectFile).not.toHaveBeenCalled();
  expect(open).not.toHaveBeenCalled();

  releaseHydration();
  await opening;
  expect(navigation.selectFile).toHaveBeenCalledWith("parent", "README.md");
  expect(navigation.line).toHaveBeenCalledWith(47);
  expect(open).toHaveBeenCalledExactlyOnceWith("parent");
  expect(navigation.selectFile.mock.invocationCallOrder[0])
    .toBeLessThan(open.mock.invocationCallOrder[0]);
});
