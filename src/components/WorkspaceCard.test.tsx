import TestRenderer, { act } from "react-test-renderer";
import { ChevronDown, ChevronRight, Diff, GitBranch, GitCommitHorizontal } from "lucide-react";
import { afterEach, beforeEach, describe, expect, test, vi } from "vitest";
import { ChatHistoryStoreProvider } from "../stores/chatHistoryContext";
import { createChatHistoryStore, resetChatHistoryRegistryForTests } from "../stores/chatHistoryStore";
import { modeExperiencePolicy } from "../lib/interactionModePolicy";
import { projectWorkspacePanel, type WorkspaceProjectionInput } from "../lib/workspacePanelProjection";
import type {
  WorkspacePanelModel,
  WorkspacePanelRow,
  WorkspacePanelSection,
  WorkspaceSectionId,
} from "../lib/workspacePanelProjection";
import { WorkspaceCard, type WorkspaceCardProps } from "./WorkspaceCard";

const backgroundJobs = vi.hoisted(() => ({
  list: vi.fn(),
  cancel: vi.fn(),
  detail: vi.fn(),
  read: vi.fn(),
}));
const executionEvents = vi.hoisted(() => ({ listen: vi.fn() }));

vi.mock("../ipc/backgroundCommandJobs", () => ({
  listBackgroundCommandJobs: backgroundJobs.list,
  cancelBackgroundCommandJob: backgroundJobs.cancel,
  getBackgroundCommandJobSnapshot: backgroundJobs.detail,
  readBackgroundCommandOutput: backgroundJobs.read,
}));

vi.mock("../ipc/executionStream", () => ({
  listenExecutionEvents: executionEvents.listen,
}));

function section(
  id: WorkspaceSectionId,
  title: string,
  rows: WorkspacePanelRow[] = [],
  overrides: Partial<WorkspacePanelSection> = {},
): WorkspacePanelSection {
  return { id, title, attention: "normal", defaultOpen: true, rows, ...overrides };
}

function model(...sections: WorkspacePanelSection[]): WorkspacePanelModel {
  return { sections, escalation: null };
}

function cardProps(
  panel: WorkspacePanelModel,
  overrides: Partial<WorkspaceCardProps> = {},
): WorkspaceCardProps {
  return {
    model: panel,
    mode: "code",
    projectLabel: "Code Dweller",
    workspaceLabel: "Main",
    onAddSource: vi.fn(),
    onRowAction: vi.fn(),
    sectionOpen: () => true,
    onToggleSection: vi.fn(),
    onExpandSection: vi.fn(),
    historyOpen: false,
    onToggleHistory: vi.fn(),
    onEscalate: vi.fn(),
    ...overrides,
  };
}

const mounted: TestRenderer.ReactTestRenderer[] = [];

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  backgroundJobs.list.mockReset().mockResolvedValue({ jobs: [], hasHistory: false, hasEverBackgrounded: false });
  backgroundJobs.cancel.mockReset().mockResolvedValue(true);
  backgroundJobs.detail.mockReset();
  backgroundJobs.read.mockReset();
  executionEvents.listen.mockReset().mockResolvedValue(() => undefined);
});

afterEach(() => {
  for (const renderer of mounted.splice(0)) act(() => renderer.unmount());
  resetChatHistoryRegistryForTests();
  vi.unstubAllGlobals();
});

async function mount(
  props: WorkspaceCardProps,
  store = createChatHistoryStore(),
): Promise<TestRenderer.ReactTestRenderer> {
  let renderer!: TestRenderer.ReactTestRenderer;
  await act(async () => {
    renderer = TestRenderer.create(
      <ChatHistoryStoreProvider store={store}>
        <WorkspaceCard {...props} />
      </ChatHistoryStoreProvider>,
    );
  });
  mounted.push(renderer);
  return renderer;
}

function text(renderer: TestRenderer.ReactTestRenderer): string {
  const visit = (node: unknown): string => {
    if (typeof node === "string" || typeof node === "number") return String(node);
    if (Array.isArray(node)) return node.map(visit).join("");
    if (!node || typeof node !== "object") return "";
    return visit((node as { children?: unknown }).children);
  };
  return visit(renderer.toJSON());
}

function click(renderer: TestRenderer.ReactTestRenderer, props: Record<string, unknown>) {
  const button = renderer.root.findByProps(props);
  act(() => button.props.onClick());
}

async function clickAsync(renderer: TestRenderer.ReactTestRenderer, props: Record<string, unknown>) {
  const button = renderer.root.findByProps(props);
  await act(async () => button.props.onClick());
}

function backgroundJob(status: string, overrides: Record<string, unknown> = {}) {
  return {
    handle: `${status}-handle`,
    jobId: `${status}-job`,
    sessionId: "surface-session",
    requestId: `${status}-request`,
    status,
    command: status === "completed" ? "bun run build" : "bun run test",
    workspace: "E:/work/project",
    startedAt: "2026-10-02T15:00:00.000Z",
    finishedAt: status === "completed" ? "2026-10-02T15:00:12.000Z" : null,
    durationMs: status === "completed" ? 12_000 : 65_000,
    stdout: "last stdout lines",
    stderr: "",
    stdoutBytes: 200,
    stderrBytes: 0,
    discardedStdoutBytes: 0,
    discardedStderrBytes: 0,
    truncated: false,
    exitCode: status === "completed" ? 0 : null,
    ...overrides,
  };
}

function backgroundOutputSnapshot() {
  return {
    ...backgroundJob("running"),
    toolCallId: "tool-call",
    agentId: null,
    origin: "chat",
    processId: 47,
    nextCursor: 12,
    nextStdoutCursor: 12,
    nextStderrCursor: 0,
    nativeExitCode: null,
    outputDetails: {
      stdoutArtifactRef: "E:/app-data/output/stdout.log",
      stderrArtifactRef: "E:/app-data/output/stderr.log",
      stdoutBytes: 28,
      stderrBytes: 0,
      stdoutTail: "latest lines",
      stderrTail: "",
      stdoutTailTruncated: true,
      stderrTailTruncated: false,
      hasMoreStdout: true,
      hasMoreStderr: false,
      complete: true,
    },
    stdout: "",
    stderr: "",
  };
}

function backgroundOutputPage(overrides: Record<string, unknown> = {}) {
  return {
    stdout: "output from the beginning\n",
    stderr: "",
    nextStdoutCursor: 12,
    nextStderrCursor: 0,
    hasMoreStdout: true,
    hasMoreStderr: false,
    stdoutBytes: 12,
    stderrBytes: 0,
    complete: true,
    truncated: false,
    ...overrides,
  };
}

function classes(renderer: TestRenderer.ReactTestRenderer): string[] {
  return renderer.root
    .findAll((node) => typeof node.props.className === "string")
    .map((node) => node.props.className as string);
}

describe("WorkspaceCard", () => {
  test("loads background tasks from its active surface session and hides never-used history", async () => {
    const store = createChatHistoryStore();
    store.setState({ sessionId: "workspace-card-session-a", workspaceRoot: "E:/work/project" });
    const props = cardProps(model());
    const renderer = await mount(props, store);

    expect(backgroundJobs.list).toHaveBeenCalledWith("workspace-card-session-a", "E:/work/project");
    expect(renderer.root.findAllByProps({ "data-workspace-background-tasks": "true" })).toHaveLength(0);

    const nextStore = createChatHistoryStore();
    nextStore.setState({ sessionId: "workspace-card-session-b", workspaceRoot: "E:/work/next" });
    await act(async () => {
      renderer.update(
        <ChatHistoryStoreProvider store={nextStore}>
          <WorkspaceCard {...props} />
        </ChatHistoryStoreProvider>,
      );
    });
    expect(backgroundJobs.list).toHaveBeenLastCalledWith("workspace-card-session-b", "E:/work/next");
  });

  test("uses runtime status and duration for active jobs and keeps History collapsed", async () => {
    const store = createChatHistoryStore();
    store.setState({ sessionId: "workspace-card-active", workspaceRoot: "E:/work/project" });
    backgroundJobs.list.mockResolvedValue({
      jobs: [backgroundJob("starting"), backgroundJob("running"), backgroundJob("completed")],
      hasHistory: true,
      hasEverBackgrounded: true,
    });
    const renderer = await mount(cardProps(model()), store);

    expect(text(renderer)).toContain("Background Tasks");
    expect(renderer.root.findByProps({ "data-background-job-status": "starting" })).toBeTruthy();
    expect(renderer.root.findByProps({ "data-background-job-status": "running" })).toBeTruthy();
    expect(text(renderer)).toContain("running");
    expect(text(renderer)).toContain("1m 5s");
    expect(text(renderer)).not.toContain("bun run build");
    expect(renderer.root.findByProps({ "data-background-history-toggle": "true" }).props["aria-expanded"]).toBe(false);

    click(renderer, { "data-background-history-toggle": "true" });
    expect(text(renderer)).toContain("bun run build");
    expect(text(renderer)).toContain("12s");
    expect(renderer.root.findByProps({ "data-background-output-toggle": "completed-handle" })).toBeTruthy();
  });

  test("loads full retained output only when requested and pages it by stream cursors", async () => {
    const sessionId = "workspace-card-output";
    const store = createChatHistoryStore();
    store.setState({ sessionId, workspaceRoot: "E:/work/project" });
    backgroundJobs.list.mockResolvedValue({
      jobs: [backgroundJob("running", { sessionId, stdout: "", stderr: "", stdoutBytes: 28 })],
      hasHistory: false,
      hasEverBackgrounded: true,
    });
    backgroundJobs.detail.mockResolvedValueOnce(backgroundOutputSnapshot());
    backgroundJobs.read
      .mockResolvedValueOnce(backgroundOutputPage())
      .mockResolvedValueOnce(backgroundOutputPage({
        stdout: "output from the next page\n",
        nextStdoutCursor: 28,
        stdoutBytes: 28,
        hasMoreStdout: false,
      }));
    const renderer = await mount(cardProps(model()), store);

    expect(renderer.root.findByProps({ "data-background-output-toggle": "running-handle" })).toBeTruthy();
    expect(backgroundJobs.detail).not.toHaveBeenCalled();
    expect(backgroundJobs.read).not.toHaveBeenCalled();
    await clickAsync(renderer, { "data-background-output-toggle": "running-handle" });

    expect(backgroundJobs.detail).toHaveBeenCalledWith(sessionId, "running-request", "running-handle");
    expect(backgroundJobs.read).toHaveBeenNthCalledWith(1, sessionId, "running-request", "running-handle", 0, 0);
    expect(text(renderer)).toContain("output from the beginning");
    expect(text(renderer)).toContain("E:/app-data/output/stdout.log");
    await clickAsync(renderer, { "data-background-output-next": "running-handle" });
    expect(backgroundJobs.read).toHaveBeenNthCalledWith(2, sessionId, "running-request", "running-handle", 12, 0);
    expect(text(renderer)).toContain("output from the next page");
  });

  test("keeps an Output action for empty records and reports detail read errors", async () => {
    const store = createChatHistoryStore();
    store.setState({ sessionId: "workspace-card-output-error", workspaceRoot: "E:/work/project" });
    backgroundJobs.list.mockResolvedValue({
      jobs: [backgroundJob("lost", {
        sessionId: "workspace-card-output-error",
        stdout: "",
        stderr: "",
        stdoutBytes: 0,
        stderrBytes: 0,
      })],
      hasHistory: true,
      hasEverBackgrounded: true,
    });
    backgroundJobs.detail.mockResolvedValueOnce(backgroundOutputSnapshot());
    backgroundJobs.read.mockRejectedValueOnce(new Error("retained output is unreadable"));
    const renderer = await mount(cardProps(model()), store);
    click(renderer, { "data-background-history-toggle": "true" });

    expect(renderer.root.findByProps({ "data-background-output-toggle": "lost-handle" })).toBeTruthy();
    await clickAsync(renderer, { "data-background-output-toggle": "lost-handle" });
    expect(text(renderer)).toContain("Could not load output: retained output is unreadable");
  });

  test("ignores a late cancel result after the Workspace session changes", async () => {
    const firstStore = createChatHistoryStore();
    firstStore.setState({ sessionId: "workspace-card-cancel-first", workspaceRoot: "E:/work/first" });
    const firstJob = backgroundJob("running", { sessionId: "workspace-card-cancel-first", command: "first command" });
    const secondJob = backgroundJob("running", { sessionId: "workspace-card-cancel-second", command: "second command" });
    backgroundJobs.list
      .mockResolvedValueOnce({ jobs: [firstJob], hasHistory: false, hasEverBackgrounded: true })
      .mockResolvedValueOnce({ jobs: [secondJob], hasHistory: false, hasEverBackgrounded: true });
    let resolveCancel!: (accepted: boolean) => void;
    const cancelPromise = new Promise<boolean>((resolve) => { resolveCancel = resolve; });
    backgroundJobs.cancel.mockReturnValueOnce(cancelPromise);
    const props = cardProps(model());
    const renderer = await mount(props, firstStore);
    let pendingCancel!: Promise<void>;
    act(() => {
      pendingCancel = renderer.root.findByProps({ "data-background-cancel": "running-handle" }).props.onClick();
    });

    const secondStore = createChatHistoryStore();
    secondStore.setState({ sessionId: "workspace-card-cancel-second", workspaceRoot: "E:/work/second" });
    await act(async () => {
      renderer.update(
        <ChatHistoryStoreProvider store={secondStore}>
          <WorkspaceCard {...props} />
        </ChatHistoryStoreProvider>,
      );
    });
    await act(async () => {
      resolveCancel(true);
      await pendingCancel;
    });

    expect(text(renderer)).toContain("second command");
    expect(text(renderer)).not.toContain("first command");
    expect(text(renderer)).not.toContain("Cancellation requested");
  });

  test("surfaces list and cancellation errors explicitly", async () => {
    const store = createChatHistoryStore();
    store.setState({ sessionId: "workspace-card-error-load", workspaceRoot: "E:/work/project" });
    backgroundJobs.list.mockRejectedValueOnce(new Error("registry unavailable"));
    const failedLoad = await mount(cardProps(model()), store);
    expect(text(failedLoad)).toContain("Background tasks could not be loaded: registry unavailable");

    const cancelStore = createChatHistoryStore();
    cancelStore.setState({ sessionId: "workspace-card-cancel", workspaceRoot: "E:/work/project" });
    backgroundJobs.list.mockResolvedValueOnce({
      jobs: [backgroundJob("running", { sessionId: "workspace-card-cancel" })],
      hasHistory: false,
      hasEverBackgrounded: true,
    });
    backgroundJobs.cancel.mockResolvedValueOnce(false);
    const renderer = await mount(cardProps(model()), cancelStore);
    await clickAsync(renderer, { "data-background-cancel": "running-handle" });

    expect(backgroundJobs.cancel).toHaveBeenCalledWith("workspace-card-cancel", "running-request", "running-handle");
    expect(text(renderer)).toContain("This task could not be cancelled.");
  });

  test("uses project identity as the header and keeps section headings visually quiet", async () => {
    const renderer = await mount(cardProps(model(section("sources", "Sources", [
      { id: "source", label: "README.md", attention: "normal" },
    ])), {
      projectLabel: "code_dweller_tauri_dev",
      workspaceLabel: null,
    }));
    expect(text(renderer)).toContain("code_dweller_tauri_dev");
    expect(text(renderer)).not.toContain("Workspace");
    const sourceToggle = renderer.root.findByProps({ "data-workspace-section-toggle": "sources" });
    expect(sourceToggle.findAll((node) => node.type === ChevronRight)).toHaveLength(0);
  });

  test("offers View all when full provenance is hidden without hiding a row", async () => {
    const onExpandSection = vi.fn();
    const renderer = await mount(cardProps(model(section("sources", "Sources", [
      { id: "serena", label: "Serena", attention: "normal" },
      { id: "web", label: "Web search", attention: "normal" },
    ], { expandable: { expanded: false, hiddenCount: 0 } })), { onExpandSection }));
    click(renderer, { "data-workspace-expand-section": "sources" });
    expect(onExpandSection).toHaveBeenCalledWith("sources", true);
  });

  test("renders change stats and forwards the row action", async () => {
    const onRowAction = vi.fn();
    const panel = model(section("changes", "Changes", [{
      id: "working-tree",
      label: "Working tree",
      attention: "action_required",
      action: { kind: "open_diff" },
      stats: { added: 147, removed: 44 },
    }]));
    const renderer = await mount(cardProps(panel, { onRowAction }));

    expect(text(renderer)).toContain("+147");
    expect(text(renderer)).toContain("-44");
    expect(text(renderer)).not.toContain("Live Diff");
    const row = renderer.root.findByProps({ "data-workspace-row": "working-tree" });
    expect(row.findAll((node) => node.type === Diff).length).toBeGreaterThan(0);
    act(() => row.props.onClick());
    expect(onRowAction).toHaveBeenCalledWith({ kind: "open_diff" });
  });

  test("renders Git branch and commit rows and forwards both actions", async () => {
    const onRowAction = vi.fn();
    const panel = model(section("git", "Git", [
      { id: "branch", label: "feature/workspace-card", attention: "normal", action: { kind: "open_branch" } },
      { id: "commit", label: "Fix workspace card", detail: "a1b2c3d", attention: "normal", action: { kind: "open_git" } },
    ]));
    const renderer = await mount(cardProps(panel, { onRowAction }));

    const branch = renderer.root.findByProps({ "data-workspace-row": "branch" });
    const commit = renderer.root.findByProps({ "data-workspace-row": "commit" });
    expect(text(renderer)).toContain("Git tools");
    expect(branch.findAll((node) => node.type === GitBranch).length).toBeGreaterThan(0);
    expect(branch.findAll((node) => node.type === ChevronDown).length).toBeGreaterThan(0);
    expect(commit.findAll((node) => node.type === GitCommitHorizontal).length).toBeGreaterThan(0);

    act(() => branch.props.onClick());
    act(() => commit.props.onClick());
    expect(onRowAction).toHaveBeenNthCalledWith(1, { kind: "open_branch" });
    expect(onRowAction).toHaveBeenNthCalledWith(2, { kind: "open_git" });
  });

  test("View all delegates source expansion and renders the expanded projection", async () => {
    const onExpandSection = vi.fn();
    const compact = model(section("sources", "Sources", [
      { id: "source-1", label: "README.md", detail: "lines 1-4", attention: "normal" },
    ], { expandable: { expanded: false, hiddenCount: 2 } }));
    const props = cardProps(compact, { onExpandSection });
    const store = createChatHistoryStore();
    const renderer = await mount(props, store);

    expect(text(renderer)).toContain("View all");
    click(renderer, { "data-workspace-expand-section": "sources" });
    expect(onExpandSection).toHaveBeenCalledWith("sources", true);

    const expanded = model(section("sources", "Sources", [
      { id: "source-1", label: "README.md", detail: "lines 1-4", attention: "normal" },
      { id: "source-2", label: "design.md", detail: "3 cited ranges", attention: "normal" },
      { id: "source-3", label: "notes.txt", attention: "normal" },
    ], { expandable: { expanded: true, hiddenCount: 0 } }));
    await act(async () => renderer.update(
      <ChatHistoryStoreProvider store={store}>
        <WorkspaceCard {...props} model={expanded} />
      </ChatHistoryStoreProvider>,
    ));
    expect(text(renderer)).toContain("design.md");
    expect(text(renderer)).toContain("3 cited ranges");
    expect(text(renderer)).toContain("Show less");
  });

  test("keeps a long default card naturally sized and always offers Add source", async () => {
    const sources = Array.from({ length: 24 }, (_, index) => ({
      id: `source-${index}`,
      label: `source-${index}.md`,
      attention: "normal" as const,
    }));
    const onAddSource = vi.fn();
    const sourceActions = <button type="button">Attach files</button>;
    const renderer = await mount(cardProps(model(section("sources", "Sources", sources)), {
      onAddSource,
      sourceActions,
      sourceActionsOpen: true,
    }));
    const card = renderer.root.findByProps({ "data-workspace-card": true });
    const body = renderer.root.findByProps({ "data-workspace-content": true });

    expect(text(renderer)).toContain("source-23.md");
    expect(text(renderer)).toContain("Attach files");
    expect(card.props.className).not.toMatch(/max-h-|overflow-y-auto/);
    expect(body.props.className).not.toContain("overflow-y-auto");
    expect(classes(renderer).some((name) => name.includes("text-body"))).toBe(true);
    expect(classes(renderer).some((name) => name.includes("h-10"))).toBe(true);

    click(renderer, { "data-workspace-source-add": true });
    expect(onAddSource).toHaveBeenCalledTimes(1);
  });

  test("an empty Sources header stays static while its add button remains active", async () => {
    const onAddSource = vi.fn();
    const renderer = await mount(cardProps(model(section("sources", "Sources")), { onAddSource }));

    expect(renderer.root.findAllByProps({ "data-workspace-section-toggle": "sources" })).toHaveLength(0);
    expect(renderer.root.findByProps({ "data-workspace-source-add": true })).toBeTruthy();
    click(renderer, { "data-workspace-source-add": true });
    expect(onAddSource).toHaveBeenCalledTimes(1);
  });

  test("expands bounded progress through both controls and enables scrolling", async () => {
    const onExpandSection = vi.fn();
    const initialRows: WorkspacePanelRow[] = [
      { id: "progress:completed", label: "4 completed", tone: "done", attention: "normal" },
      ...Array.from({ length: 5 }, (_, index) => ({
        id: `task:${index + 1}`,
        label: `Task ${index + 1}`,
        tone: "live" as const,
        attention: "normal" as const,
      })),
    ];
    const compact = model(section("progress", "Progress", initialRows, {
      expandable: { expanded: false, hiddenCount: 4 },
    }));
    const props = cardProps(compact, { onExpandSection });
    const store = createChatHistoryStore();
    const renderer = await mount(props, store);

    click(renderer, { "data-workspace-progress-row": "progress:completed" });
    expect(onExpandSection).toHaveBeenCalledWith("progress", true);
    click(renderer, { "data-workspace-expand-section": "progress" });
    expect(onExpandSection).toHaveBeenLastCalledWith("progress", true);

    const expanded = model(section("progress", "Progress", Array.from({ length: 10 }, (_, index) => ({
      id: `task:${index + 1}`,
      label: `Task ${index + 1}`,
      tone: index === 0 ? "done" : "live",
      attention: "normal",
    })), { expandable: { expanded: true, hiddenCount: 0 } }));
    await act(async () => renderer.update(
      <ChatHistoryStoreProvider store={store}>
        <WorkspaceCard {...props} model={expanded} />
      </ChatHistoryStoreProvider>,
    ));

    expect(text(renderer)).toContain("Task 10");
    expect(text(renderer)).toContain("Show less");
    expect(renderer.root.findByProps({ "data-workspace-card": true }).props.className)
      .toContain("max-h-[calc(100%-4.5rem)]");
    expect(renderer.root.findByProps({ "data-workspace-content": true }).props.className)
      .toContain("overflow-y-auto");
  });

  test("only the hidden-completed affordance expands progress", async () => {
    const onExpandSection = vi.fn();
    const props = cardProps(model(section("progress", "Progress", [
      { id: "progress:completed", label: "2 completed", tone: "done", attention: "normal" },
      { id: "task:done-task", label: "Completed task", tone: "done", attention: "normal" },
    ], { expandable: { expanded: false, hiddenCount: 2 } })), { onExpandSection });
    const renderer = await mount(props);

    const completedCount = renderer.root.findByProps({ "data-workspace-progress-row": "progress:completed" });
    const completedTask = renderer.root.findByProps({ "data-workspace-task": "task:done-task" });
    expect(completedTask.type).toBe("div");
    expect(completedTask.findAll((node) => typeof node.props.className === "string" && node.props.className.includes("line-clamp-2")).length)
      .toBeGreaterThan(0);
    expect(renderer.root.findAllByProps({ "data-workspace-progress-row": "task:done-task" })).toHaveLength(0);
    act(() => completedCount.props.onClick());
    expect(onExpandSection).toHaveBeenCalledWith("progress", true);
  });

  test("shows agent history only when opened and presents only projected rows", async () => {
    const agents = section("subagents", "Agents", [
      { id: "run-live", label: "CODING 1", detail: "working", tone: "live", attention: "normal" },
    ], {
      summary: "1 working · 1 completed",
      history: [{ id: "run-done", label: "CODING 0", detail: "complete", tone: "muted", attention: "normal" }],
    });
    const onToggleHistory = vi.fn();
    const props = cardProps(model(agents), { onToggleHistory });
    const store = createChatHistoryStore();
    const renderer = await mount(props, store);

    expect(text(renderer)).toContain("CODING 1");
    expect(text(renderer)).not.toContain("CODING 0");
    expect(text(renderer)).not.toContain("Elapsed");
    expect(text(renderer)).toContain("1 completed");
    click(renderer, { "data-workspace-history-toggle": true });
    expect(onToggleHistory).toHaveBeenCalledWith(true);

    await act(async () => renderer.update(
      <ChatHistoryStoreProvider store={store}>
        <WorkspaceCard {...props} historyOpen />
      </ChatHistoryStoreProvider>,
    ));
    expect(text(renderer)).toContain("CODING 0");
    expect(renderer.root.findByProps({ "data-workspace-card": true }).props.className)
      .toContain("max-h-[calc(100%-4.5rem)]");
  });

  test("uses branch picker presence as the other explicit scroll state", async () => {
    const renderer = await mount(cardProps(model(section("git", "Git tools", [
      { id: "branch", label: "main", attention: "normal", action: { kind: "open_branch" } },
    ])), { branchPicker: <div>Choose branch</div> }));

    expect(text(renderer)).toContain("Choose branch");
    expect(renderer.root.findByProps({ "data-workspace-card": true }).props.className)
      .toContain("max-h-[calc(100%-4.5rem)]");
    expect(renderer.root.findByProps({ "data-workspace-content": true }).props.className)
      .toContain("overflow-y-auto");
    const body = renderer.root.findByProps({ "data-workspace-section": "git" });
    expect(body.findAllByProps({ "data-workspace-branch-picker": true })).toHaveLength(1);
  });

  test("keeps Caveman's supplied model free of Git and toggles sections through the parent", async () => {
    const onToggleSection = vi.fn();
    const props = cardProps(model(section("subagents", "Agents", [
      { id: "agent", label: "Research", attention: "normal" },
    ])), { mode: "caveman", onToggleSection, sectionOpen: () => false });
    const renderer = await mount(props);

    expect(renderer.root.findAllByProps({ "data-workspace-section": "git" })).toHaveLength(0);
    expect(renderer.root.findByProps({ "data-workspace-section": "subagents" })).toBeTruthy();
    click(renderer, { "data-workspace-section-toggle": "subagents" });
    expect(onToggleSection).toHaveBeenCalledWith("subagents", true);
  });

  test("renders bounded Code projection rows and keeps Git out of Caveman", async () => {
    const input: WorkspaceProjectionInput = {
      mode: "code",
      project: { label: "workspace-card-fixture", branch: "feature/card" },
      workspace: { state: "ready", value: { placement: "direct", finalization: null } },
      runs: {
        state: "ready",
        value: Array.from({ length: 5 }, (_, index) => ({
          id: `run-${index + 1}`,
          displayName: `CODING ${index + 1}`,
          status: "working" as const,
        })),
      },
      edits: { pendingFiles: 0, appliedFiles: 0, added: 0, removed: 0 },
      git: { state: "ready", value: { changedFiles: 1 } },
      liveDiff: { state: "ready", value: { added: 147, removed: 44 } },
      inputs: [],
      sources: {
        state: "ready",
        value: Array.from({ length: 8 }, (_, index) => ({
          id: `source-${index + 1}`,
          label: `source-${index + 1}.md`,
          kind: "document" as const,
          openable: true,
        })),
      },
      outputs: Array.from({ length: 5 }, (_, index) => ({
        key: `output-${index + 1}`,
        label: `file-${index + 1}.txt`,
      })),
      plan: {
        tasks: Array.from({ length: 8 }, (_, index) => ({
          id: `task-${index + 1}`,
          label: `Plan task ${index + 1}`,
          status: index < 5 ? "done" as const : "pending" as const,
        })),
        currentTaskId: "task-8",
      },
      progressExpanded: false,
    };
    const codeModel = projectWorkspacePanel(input, modeExperiencePolicy("code"));
    const codeProgress = codeModel.sections.find((item) => item.id === "progress")!;
    const codeSources = codeModel.sections.find((item) => item.id === "sources")!;
    const codeOutputs = codeModel.sections.find((item) => item.id === "outputs")!;
    const codeAgents = codeModel.sections.find((item) => item.id === "subagents")!;
    expect(codeModel.sections.find((item) => item.id === "git")?.rows.map((row) => row.id))
      .toEqual(["git:changes", "git:branch", "git:action"]);
    expect(codeProgress.rows.map((row) => row.id)).toEqual(["progress:completed", "task:task-8"]);
    expect(codeProgress.expandable).toEqual({ expanded: false, hiddenCount: 7 });
    expect(codeSources.rows.map((row) => row.label)).toEqual(["source-1.md", "source-2.md", "source-3.md"]);
    expect(codeSources.expandable).toEqual({ expanded: false, hiddenCount: 5 });
    expect(codeOutputs.rows.map((row) => row.label)).toEqual(["file-1.txt", "file-2.txt", "file-3.txt"]);
    expect(codeOutputs.expandable).toEqual({ expanded: false, hiddenCount: 2 });
    expect(codeAgents.rows).toHaveLength(3);
    expect(codeAgents.expandable).toEqual({ expanded: false, hiddenCount: 2 });

    const onExpandSection = vi.fn();
    const codeRenderer = await mount(cardProps(codeModel, { onExpandSection }));
    click(codeRenderer, { "data-workspace-progress-row": "progress:completed" });
    expect(onExpandSection).toHaveBeenCalledWith("progress", true);
    expect(text(codeRenderer)).toContain("Git tools");
    expect(text(codeRenderer)).toContain("+147");
    expect(text(codeRenderer)).not.toContain("source-4.md");
    expect(text(codeRenderer)).not.toContain("file-4.txt");
    expect(codeRenderer.root.findByProps({ "data-workspace-card": true }).props["data-main-workspace-pane"])
      .toBe(true);
    expect(codeRenderer.root.findByProps({ "data-workspace-card": true }).props["data-workspace-interface"])
      .toBe("coding");

    const cavemanModel = projectWorkspacePanel({ ...input, mode: "caveman" }, modeExperiencePolicy("caveman"));
    expect(cavemanModel.sections.some((item) => item.id === "git")).toBe(false);
    const cavemanRenderer = await mount(cardProps(cavemanModel, { mode: "caveman" }));
    expect(text(cavemanRenderer)).not.toContain("Git tools");
    expect(cavemanRenderer.root.findByProps({ "data-workspace-card": true }).props["data-workspace-interface"])
      .toBe("office");
  });
});
