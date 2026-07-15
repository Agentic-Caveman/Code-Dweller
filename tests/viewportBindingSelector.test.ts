import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import {
  bindableViewportTasks,
  isValidViewportBinding,
} from "../src/components/AgentViewportPanel";
import type { TaskBoardTask, TaskStatus } from "../src/ipc/taskBoard";

function makeTask(taskId: string, status: TaskStatus, description = taskId): TaskBoardTask {
  return {
    id: `id-${taskId}`,
    taskId,
    description,
    status,
    created: "2026-07-12T00:00:00.000Z",
    source: "test",
    priority: "normal",
    stateHistory: [],
  };
}

describe("viewport Binding selector — non-terminal options", () => {
  test("bindableViewportTasks drops completed, failed, and cancelled", () => {
    const tasks = [
      makeTask("T-active", "active"),
      makeTask("T-queued", "queued"),
      makeTask("T-done", "completed"),
      makeTask("T-fail", "failed"),
      makeTask("T-cancel", "cancelled"),
      makeTask("T-review", "pending_user_review"),
      makeTask("T-delegated", "delegated"),
    ];
    const bindable = bindableViewportTasks(tasks);
    const ids = bindable.map((t) => t.taskId);
    expect(ids).toEqual(["T-active", "T-queued", "T-review", "T-delegated"]);
    expect(ids).not.toContain("T-done");
    expect(ids).not.toContain("T-fail");
    expect(ids).not.toContain("T-cancel");
  });

  test("selector count derives from the filtered collection only", () => {
    const tasks = [
      makeTask("A", "active"),
      makeTask("B", "completed"),
      makeTask("C", "failed"),
      makeTask("D", "cancelled"),
      makeTask("E", "queued"),
    ];
    const bindable = bindableViewportTasks(tasks);
    expect(bindable.length).toBe(2);
    expect(bindable.every((t) => t.status !== "completed" && t.status !== "failed" && t.status !== "cancelled")).toBe(
      true,
    );
  });

  test("session binding is always valid", () => {
    expect(isValidViewportBinding("session", [])).toBe(true);
    expect(isValidViewportBinding("session", [makeTask("T-1", "active")])).toBe(true);
  });

  test("active task binding is valid; terminal/removed are invalid", () => {
    const active = makeTask("T-live", "active");
    const bindable = bindableViewportTasks([active, makeTask("T-done", "completed")]);
    expect(isValidViewportBinding("T-live", bindable)).toBe(true);
    expect(isValidViewportBinding("T-done", bindable)).toBe(false);
    expect(isValidViewportBinding("T-missing", bindable)).toBe(false);
  });

  test("transition active → completed invalidates selection (SESSION_BINDING fallback)", () => {
    let tasks = [makeTask("T-1", "active"), makeTask("T-2", "queued")];
    let bindable = bindableViewportTasks(tasks);
    expect(isValidViewportBinding("T-1", bindable)).toBe(true);

    tasks = [makeTask("T-1", "completed"), makeTask("T-2", "queued")];
    bindable = bindableViewportTasks(tasks);
    expect(isValidViewportBinding("T-1", bindable)).toBe(false);
    expect(isValidViewportBinding("T-2", bindable)).toBe(true);
  });

  test("transition active → failed and → cancelled invalidate selection", () => {
    for (const terminal of ["failed", "cancelled"] as TaskStatus[]) {
      const bindable = bindableViewportTasks([makeTask("T-x", terminal)]);
      expect(bindable).toHaveLength(0);
      expect(isValidViewportBinding("T-x", bindable)).toBe(false);
    }
  });

  test("removed task leaves the selector collection and invalidates binding", () => {
    let tasks = [makeTask("T-keep", "active"), makeTask("T-gone", "delegated")];
    let bindable = bindableViewportTasks(tasks);
    expect(isValidViewportBinding("T-gone", bindable)).toBe(true);

    tasks = [makeTask("T-keep", "active")];
    bindable = bindableViewportTasks(tasks);
    expect(isValidViewportBinding("T-gone", bindable)).toBe(false);
    expect(isValidViewportBinding("T-keep", bindable)).toBe(true);
  });
});

describe("AgentViewportPanel Binding selector wiring", () => {
  const source = readFileSync(join(import.meta.dir, "../src/components/AgentViewportPanel.tsx"), "utf8");

  test("uses bindableTasks for count, map, labels, and selection validity", () => {
    expect(source).toContain("const bindableTasks = useMemo(() => bindableViewportTasks(tasks), [tasks]);");
    expect(source).toContain("data-task-selector-count={bindableTasks.length}");
    expect(source).toContain("bindableTasks.map((task) =>");
    expect(source).toContain("bindableTasks.map((task) => STATUS_META[task.status]");
    expect(source).toContain("isValidViewportBinding(selectedBinding, bindableTasks)");
    expect(source).toContain("setSelectedBinding(SESSION_BINDING)");
    expect(source).toContain('import { isTerminalTaskStatus } from "./taskBoardModel"');
  });

  test("Binding selector options list maps bindableTasks, not unfiltered tasks", () => {
    const selectorRegion = source.slice(source.indexOf('data-viewport-task-selector="true"'));
    const optionMapIdx = selectorRegion.indexOf(".map((task) =>");
    expect(optionMapIdx).toBeGreaterThan(-1);
    const before = selectorRegion.slice(Math.max(0, optionMapIdx - 40), optionMapIdx);
    expect(before).toContain("bindableTasks");
  });
});
