import { beforeEach, expect, test, vi } from "vitest";
import { openAgentRunSource, uniqueWorkspaceFilenameMatch } from "./openAgentRunSource";
import type { AgentRunSource } from "../ipc/agentRuns";
import { planProjectionForSession, usePlanArtifactStore } from "../stores/planArtifactStore";
import { sessionWorkspaceHasSurface, useWorkspaceLayoutStore } from "../stores/workspaceLayoutStore";

const navigation = vi.hoisted(() => ({
  selectFile: vi.fn().mockResolvedValue(undefined),
  selectCitationPreview: vi.fn(), showCitationError: vi.fn(),
  line: vi.fn(), tab: vi.fn(),
  selectedBySession: {} as Record<string, string>,
  errorsByFile: {} as Record<string, string>,
}));
const folders = vi.hoisted(() => ({
  list: vi.fn().mockResolvedValue({ folders: [] }),
  read: vi.fn().mockResolvedValue({ content: "source text", startLine: 1, endLine: 1, totalLines: 1 }),
  extra: vi.fn().mockResolvedValue({
    path: "E:/writable/lib/executor.rs", content: "writable text", readOnly: true,
    tooLarge: false, sizeBytes: 13, limitBytes: 1_000_000, message: null,
  }),
  userRead: vi.fn().mockImplementation(async (path: string) => ({
    path, content: Array.from({ length: 9000 }, (_, i) => `line ${i + 1}`).join("\n"), readOnly: true,
    tooLarge: false, sizeBytes: 90000, limitBytes: 1_000_000, message: null,
  })),
  search: vi.fn().mockResolvedValue({ query: "", files: [], directoryStats: [] }),
}));
vi.mock("../ipc/trackedFolders", () => ({
  trackedFoldersList: folders.list,
  trackedFolderReadFile: folders.read,
}));
vi.mock("../ipc/codeMode", () => ({
  codeModeReadAdditionalCitationFile: folders.extra,
  codeModeOpenUserCitation: folders.userRead,
  codeModeWorkspaceFileSearch: folders.search,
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
vi.mock("../ipc/sessions", () => ({
  sessionWorkspaceStatus: async (id: string) => ({ resolution: "assigned", assignment: {
    effectiveRoot: id === "worker" ? "E:/private/worker" : "E:/project",
  } }),
}));
vi.mock("../stores/codeModeStore", () => {
  const store = (id: string) => ({ getState: () => ({ workspaceRoot: "E:/project",
    lastError: navigation.errorsByFile[`${id}:${navigation.selectedBySession[id]}`] ?? null,
    selectFile: (path: string) => {
      navigation.selectedBySession[id] = path;
      return navigation.selectFile(id, path);
    },
    selectCitationPreview: (file: unknown, offset: number) => navigation.selectCitationPreview(id, file, offset),
    showCitationError: (path: string, error: string) => navigation.showCitationError(id, path, error),
    requestCodeLineFocus: navigation.line, requestCodeTabFocus: navigation.tab }) });
  return { findCodeModeStore: store, codeModeStoreForSessionId: store };
});

beforeEach(() => {
  vi.clearAllMocks();
  navigation.selectedBySession = {};
  navigation.errorsByFile = {};
  owner.enabled = false;
  hydration.wait.mockResolvedValue(undefined);
  folders.list.mockResolvedValue({ folders: [] });
  folders.read.mockResolvedValue({ content: "source text", startLine: 1, endLine: 1, totalLines: 1 });
  folders.extra.mockResolvedValue({ path: "E:/writable/lib/executor.rs",
    content: "writable text", readOnly: true, tooLarge: false, sizeBytes: 13, limitBytes: 1_000_000, message: null });
  folders.userRead.mockImplementation(async (path: string) => ({
    path, content: Array.from({ length: 9000 }, (_, i) => `line ${i + 1}`).join("\n"), readOnly: true,
    tooLarge: false, sizeBytes: 90000, limitBytes: 1_000_000, message: null,
  }));
  folders.search.mockResolvedValue({ query: "", files: [], directoryStats: [] });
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
  expect(folders.userRead).toHaveBeenCalledWith("README.md", "parent");
  expect(navigation.selectCitationPreview).toHaveBeenCalledWith("parent", expect.objectContaining({ readOnly: true }), 0);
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
  expect(navigation.selectCitationPreview).toHaveBeenCalledWith("parent", expect.objectContaining({ readOnly: true }), 0);
  expect(navigation.selectFile).not.toHaveBeenCalled();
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

test("an absolute worker citation opens as a user preview without switching to the agent workspace", async () => {
  const open = vi.fn();
  await openAgentRunSource({ sourcePath: "E:/private/worker/the_cave/audit.md:12" } as AgentRunSource,
    "parent", "E:/project", open);
  expect(open).toHaveBeenCalledWith("parent");
  expect(folders.userRead).toHaveBeenCalledWith("E:/private/worker/the_cave/audit.md", "parent");
  expect(navigation.selectCitationPreview).toHaveBeenCalledWith("parent", expect.objectContaining({ readOnly: true }), 0);
  expect(navigation.selectFile).not.toHaveBeenCalled();
  expect(navigation.line).toHaveBeenCalledWith(12);
});

test("a relative citation remains owned by the session that cited it", async () => {
  const open = vi.fn();
  await openAgentRunSource({ sourcePath: "src/main.rs" } as AgentRunSource, "parent", "E:/project", open);
  expect(open).toHaveBeenCalledWith("parent");
  expect(folders.userRead).toHaveBeenCalledWith("src/main.rs", "parent");
  expect(navigation.selectCitationPreview).toHaveBeenCalledWith("parent", expect.objectContaining({ readOnly: true }), 0);
});

test("a worker's historical bare boot.rs link resolves only the unique exact filename in its own project", async () => {
  folders.userRead.mockRejectedValueOnce(new Error("Cited path is unavailable: The system cannot find the file specified. (os error 2)"));
  folders.search.mockResolvedValueOnce({ query: "boot.rs", files: [
    { path: "src-tauri/src/boot.rs" }, { path: "scripts/check_boot.rs.txt" },
  ], directoryStats: [] });
  const open = vi.fn();
  await openAgentRunSource({ sourcePath: "boot.rs:142" } as AgentRunSource,
    "worker", "E:/project", open);
  expect(folders.search).toHaveBeenCalledExactlyOnceWith("boot.rs", "worker");
  expect(folders.userRead).toHaveBeenNthCalledWith(1, "boot.rs", "worker");
  expect(folders.userRead).toHaveBeenNthCalledWith(2, "src-tauri/src/boot.rs", "worker");
  expect(navigation.line).toHaveBeenCalledWith(142);
  expect(open).toHaveBeenCalledWith("worker");
});

test("ambiguous worker basename citations show an error instead of choosing another file", async () => {
  folders.userRead.mockRejectedValueOnce(new Error("Cited path is unavailable: No such file or directory (os error 2)"));
  folders.search.mockResolvedValueOnce({ query: "boot.rs", files: [
    { path: "src-tauri/src/boot.rs" }, { path: "other/boot.rs" },
  ], directoryStats: [] });
  await openAgentRunSource({ sourcePath: "boot.rs" } as AgentRunSource,
    "worker", "E:/project", vi.fn());
  expect(folders.userRead).toHaveBeenCalledExactlyOnceWith("boot.rs", "worker");
  expect(navigation.showCitationError).toHaveBeenCalledWith("worker", "boot.rs",
    expect.stringContaining("Ambiguous file citation"));
});

test("a permission failure never triggers filename search or unscoped fallback", async () => {
  folders.userRead.mockRejectedValueOnce(new Error("file access denied (os error 5)"));
  await openAgentRunSource({ sourcePath: "boot.rs" } as AgentRunSource,
    "worker", "E:/project", vi.fn());
  expect(folders.search).not.toHaveBeenCalled();
  expect(folders.userRead).toHaveBeenCalledOnce();
});

test("filename recovery rejects ambiguous and non-exact candidate names", () => {
  expect(uniqueWorkspaceFilenameMatch("boot.rs", [{ path: "src/boot.rs" }, { path: "src/my_boot.rs" }]))
    .toEqual({ path: "src/boot.rs" });
  expect(uniqueWorkspaceFilenameMatch("boot.rs", [{ path: "src/boot.rs" }, { path: "elsewhere/boot.rs" }]))
    .toBe("ambiguous");
  expect(uniqueWorkspaceFilenameMatch("src/boot.rs", [{ path: "src/boot.rs" }])).toBeNull();
});

test("first citation click waits for Files hydration before selecting the user preview", async () => {
  owner.enabled = true;
  let releaseHydration!: () => void;
  hydration.wait.mockReturnValueOnce(new Promise<void>((resolve) => { releaseHydration = resolve; }));
  const open = vi.fn();
  const opening = openAgentRunSource({ sourcePath: "E:/project/README.md:47" } as AgentRunSource,
    "parent", "E:/project", open);
  await vi.waitFor(() => expect(hydration.wait).toHaveBeenCalledOnce());
  expect(navigation.selectCitationPreview).not.toHaveBeenCalled();
  expect(open).not.toHaveBeenCalled();

  releaseHydration();
  await opening;
  expect(navigation.selectCitationPreview).toHaveBeenCalledWith("parent", expect.objectContaining({ readOnly: true }), 0);
  expect(navigation.line).toHaveBeenCalledWith(47);
  expect(open).toHaveBeenCalledExactlyOnceWith("parent");
  expect(navigation.selectCitationPreview.mock.invocationCallOrder[0])
    .toBeLessThan(open.mock.invocationCallOrder[0]);
});

test("full nested project-relative citation selects the exact file and line, without basename search", async () => {
  const open = vi.fn();
  await openAgentRunSource({ sourcePath: "src/flint/executor.rs:2702" } as AgentRunSource, "parent", "E:/project", open);
  expect(folders.userRead).toHaveBeenCalledExactlyOnceWith("src/flint/executor.rs", "parent");
  expect(navigation.line).toHaveBeenCalledWith(2702);
  expect(folders.list).not.toHaveBeenCalled();
  expect(open).toHaveBeenCalledOnce();
});

test("an exact absolute citation opens via the user viewer, not an agent's tracked folders", async () => {
  folders.list.mockResolvedValue({ folders: [{
    id: "tracked-1", canonicalPath: "E:/secondary", availability: "available",
  }] });
  folders.read.mockResolvedValue({
    content: "line 7902\nline 7903", startLine: 7902, endLine: 7903, totalLines: 9000,
  });
  const open = vi.fn();
  await openAgentRunSource({ sourcePath: "E:/secondary/src/flint/executor.rs:8002" } as AgentRunSource,
    "parent", "E:/project", open);
  expect(folders.userRead).toHaveBeenCalledWith("E:/secondary/src/flint/executor.rs", "parent");
  expect(folders.read).not.toHaveBeenCalled();
  expect(folders.list).not.toHaveBeenCalled();
  expect(navigation.selectCitationPreview).toHaveBeenCalledWith("parent",
    expect.objectContaining({ path: "E:/secondary/src/flint/executor.rs", readOnly: true }), 0);
  expect(navigation.line).toHaveBeenCalledWith(8002);
  expect(navigation.selectFile).not.toHaveBeenCalled();
  expect(open).toHaveBeenCalledOnce();
});

test("an exact absolute citation into an added folder uses the user viewer command", async () => {
  const open = vi.fn();
  await openAgentRunSource({ sourcePath: "E:/writable/lib/executor.rs:27" } as AgentRunSource, "parent", "E:/project", open);
  expect(folders.userRead).toHaveBeenCalledExactlyOnceWith("E:/writable/lib/executor.rs", "parent");
  expect(folders.extra).not.toHaveBeenCalled();
  expect(navigation.selectCitationPreview).toHaveBeenCalledWith("parent",
    expect.objectContaining({ readOnly: true, path: "E:/writable/lib/executor.rs" }), 0);
  expect(navigation.line).toHaveBeenCalledWith(27);
});

test("clicking a delegated report citation is a user viewer operation, not a worker folder operation", async () => {
  const open = vi.fn();
  const external = "E:/experimental/src/components/chat/CavemanGeneratedOpenUI.tsx:178";
  await openAgentRunSource({ sourcePath: external } as AgentRunSource,
    "worker", "E:/private/worker", open);
  expect(folders.list).not.toHaveBeenCalled();
  expect(folders.extra).not.toHaveBeenCalled();
  expect(folders.userRead).toHaveBeenCalledWith("E:/experimental/src/components/chat/CavemanGeneratedOpenUI.tsx", "worker");
  expect(navigation.selectCitationPreview).toHaveBeenCalledWith("worker",
    expect.objectContaining({ readOnly: true }), 0);
  expect(open).toHaveBeenCalledWith("worker");
  expect(navigation.line).toHaveBeenCalledWith(178);
});

test("operating system access errors remain visible in the originating Files pane", async () => {
  folders.userRead.mockRejectedValueOnce(new Error("Access is denied. (os error 5)"));
  const open = vi.fn();
  await openAgentRunSource({ sourcePath: "E:/experimental/src/secret.tsx:12" } as AgentRunSource,
    "worker", "E:/private/worker", open);
  expect(folders.list).not.toHaveBeenCalled();
  expect(folders.extra).not.toHaveBeenCalled();
  expect(navigation.showCitationError).toHaveBeenCalledWith("worker", "E:/experimental/src/secret.tsx",
    expect.stringContaining("Access is denied"));
  expect(open).toHaveBeenCalledWith("worker");
});

test("an out-of-range tracked-folder citation shows an error instead of a misleading blank file", async () => {
  folders.list.mockResolvedValue({ folders: [{
    id: "tracked-1", canonicalPath: "E:/secondary", availability: "available",
  }] });
  folders.userRead.mockResolvedValueOnce({ path: "E:/secondary/src/flint/executor.rs", content: "one\ntwo", readOnly: true,
    tooLarge: false, sizeBytes: 7, limitBytes: 1_000_000, message: null });
  const open = vi.fn();
  await openAgentRunSource({ sourcePath: "E:/secondary/src/flint/executor.rs:5100" } as AgentRunSource,
    "parent", "E:/project", open);
  expect(navigation.showCitationError).toHaveBeenCalledWith("parent", "E:/secondary/src/flint/executor.rs",
    expect.stringContaining("past the end"));
  expect(navigation.selectCitationPreview).not.toHaveBeenCalled();
  expect(open).toHaveBeenCalledOnce();
});

test("an unavailable absolute citation fails visibly without trying a different file", async () => {
  folders.userRead.mockRejectedValueOnce(new Error("Cited path is unavailable: file not found (os error 2)"));
  const open = vi.fn();
  await openAgentRunSource({ sourcePath: "E:/stranger/src/executor.rs:27" } as AgentRunSource,
    "parent", "E:/project", open);
  expect(navigation.showCitationError).toHaveBeenCalledWith("parent", "E:/stranger/src/executor.rs",
    expect.stringContaining("Cited path is unavailable"));
  expect(navigation.selectFile).not.toHaveBeenCalled();
  expect(navigation.line).not.toHaveBeenCalled();
  expect(open).toHaveBeenCalledOnce();
});

test("a directory citation opens natively without creating a Files preview", async () => {
  folders.userRead.mockResolvedValueOnce(null);
  const open = vi.fn();
  await openAgentRunSource({ sourcePath: "C:\\Users\\sampleuser\\.cache" } as AgentRunSource, "parent", "E:/project", open);
  expect(folders.userRead).toHaveBeenCalledExactlyOnceWith("C:/Users/sampleuser/.cache", "parent");
  expect(open).not.toHaveBeenCalled();
  expect(navigation.selectCitationPreview).not.toHaveBeenCalled();
  expect(folders.list).not.toHaveBeenCalled();
});
