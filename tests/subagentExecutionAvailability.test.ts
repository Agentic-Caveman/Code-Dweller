import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import {
  isSubagentExecutionAvailable,
  isSubagentExecutionAvailableFromInferenceStatus,
  SUBAGENT_EXECUTION_UNAVAILABLE_CODE,
  SUBAGENT_EXECUTION_UNAVAILABLE_MESSAGE,
  SUBAGENT_EXECUTION_UNAVAILABLE_NOTICE,
} from "../src/lib/subagentExecutionAvailability";

describe("isSubagentExecutionAvailable", () => {
  test("role both is available even without a separate sub-agent route", () => {
    expect(
      isSubagentExecutionAvailable({
        modelRole: "both",
        subagentModelId: null,
        subagentRoute: null,
      }),
    ).toBe(true);
  });

  test("complete separate sub-agent route is available", () => {
    expect(
      isSubagentExecutionAvailable({
        modelRole: "caveman",
        subagentModelId: "gpt-5.4",
        subagentRoute: "frontier",
      }),
    ).toBe(true);
  });

  test("subagentModelId alone is not availability", () => {
    expect(
      isSubagentExecutionAvailable({
        modelRole: "caveman",
        subagentModelId: "gpt-5.4",
        subagentRoute: null,
      }),
    ).toBe(false);
    expect(
      isSubagentExecutionAvailable({
        modelRole: "caveman",
        subagentModelId: "gpt-5.4",
        subagentRoute: "   ",
      }),
    ).toBe(false);
  });

  test("incomplete route without model id is denied", () => {
    expect(
      isSubagentExecutionAvailable({
        modelRole: "caveman",
        subagentModelId: "",
        subagentRoute: "local",
      }),
    ).toBe(false);
  });

  test("null / undefined status is denied", () => {
    expect(isSubagentExecutionAvailable(null)).toBe(false);
    expect(isSubagentExecutionAvailable(undefined)).toBe(false);
  });

  test("InferenceStatus wrapper matches the named helper", () => {
    expect(
      isSubagentExecutionAvailableFromInferenceStatus({
        modelRole: "both",
        subagentModelId: null,
        subagentRoute: null,
      }),
    ).toBe(true);
  });
});

describe("agentic send path availability contracts", () => {
  const storeSource = readFileSync("src/stores/chatHistoryStore.ts", "utf-8");

  test("manual force planning gates on the named availability helper", () => {
    expect(storeSource).toContain("isSubagentExecutionAvailableFromInferenceStatus(status)");
    expect(storeSource).toContain("forcePlanning && !subagentExecutionAvailable");
    expect(storeSource).toContain("SUBAGENT_EXECUTION_UNAVAILABLE_NOTICE");
  });

  test("manual forcePlanning detection is independent of status.loaded", () => {
    // Unloaded /agentic-planning must still set forcePlanning so the exact
    // sub-agent notice runs before the generic no-model branch.
    expect(storeSource).toMatch(
      /const forcePlanning\s*=\s*[\s\S]*?forceAgenticPlanning === true[\s\S]*?\(mode === "agentic" \|\| mode === "code"\);/,
    );
    const forceBlock = storeSource.match(
      /const forcePlanning\s*=\s*[\s\S]*?;/,
    )?.[0] ?? "";
    expect(forceBlock).not.toContain("status.loaded");
    // Notice branch appears before the generic no-model branch.
    const noticeIdx = storeSource.indexOf("forcePlanning && !subagentExecutionAvailable");
    const noModelIdx = storeSource.indexOf("if (!status.loaded)");
    expect(noticeIdx).toBeGreaterThan(0);
    expect(noModelIdx).toBeGreaterThan(noticeIdx);
  });

  test("manual denial uses the exact notice constant text", () => {
    expect(SUBAGENT_EXECUTION_UNAVAILABLE_NOTICE).toBe(
      "Sub-agent execution is not available. Load a model with role “both”, or configure a complete separate sub-agent model and route, then try /agentic-planning again.",
    );
    expect(storeSource).toContain("content: SUBAGENT_EXECUTION_UNAVAILABLE_NOTICE");
    expect(storeSource).toContain("await get().saveCurrentSession()");
  });

  test("automatic promotion requires availability before the classifier", () => {
    expect(storeSource).toContain("subagentExecutionAvailable &&");
    expect(storeSource).toContain(
      "shouldUseAgenticPlanning({ mode, message: userContent, tasks: useTaskBoardStore.getState().tasks })",
    );
    // plan-first still arms without availability (CAVEMAN fallback path).
    expect(storeSource).toContain(
      "let planFirstRequested = status.loaded && !forcePlanning && planFirstArmedNow",
    );
  });
});

describe("user-direct typed failure constants", () => {
  test("exact code and message for pre-write rejection", () => {
    expect(SUBAGENT_EXECUTION_UNAVAILABLE_CODE).toBe("SUBAGENT_EXECUTION_UNAVAILABLE");
    expect(SUBAGENT_EXECUTION_UNAVAILABLE_MESSAGE).toBe(
      "Sub-agent execution is not available. Load a model with role “both”, or configure a complete separate sub-agent model and route before adding a user-direct task.",
    );
  });

  test("backend create path rejects user-direct before write_tasks", () => {
    const board = readFileSync("src-tauri/src/task_board.rs", "utf-8");
    const createStart = board.indexOf("pub fn task_board_create_task");
    const writeTasks = board.indexOf("write_tasks(&paths, &tasks)?", createStart);
    const gate = board.indexOf("is_subagent_execution_available", createStart);
    const userDirect = board.indexOf('source == "user-direct"', createStart);
    expect(createStart).toBeGreaterThanOrEqual(0);
    expect(userDirect).toBeGreaterThan(createStart);
    expect(gate).toBeGreaterThan(userDirect);
    expect(writeTasks).toBeGreaterThan(gate);
    expect(board).toContain("SUBAGENT_EXECUTION_UNAVAILABLE_USER_DIRECT_MESSAGE");
    // Dedicated typed error — not wrapped as TASK_BOARD_FAILED.
    expect(board).toContain("CommandError::SubagentExecutionUnavailable");
    const createSlice = board.slice(createStart, writeTasks);
    expect(createSlice).toContain("CommandError::SubagentExecutionUnavailable");
    expect(createSlice).not.toContain("CommandError::TaskBoardFailed");
  });

  test("CommandError exposes dedicated SUBAGENT_EXECUTION_UNAVAILABLE wire code", () => {
    const commands = readFileSync("src-tauri/src/commands.rs", "utf-8");
    expect(commands).toContain("SubagentExecutionUnavailable(String)");
    // serde tag rename_all SCREAMING_SNAKE_CASE → SUBAGENT_EXECUTION_UNAVAILABLE
    expect(commands).toContain('rename_all = "SCREAMING_SNAKE_CASE"');
    expect(commands).toMatch(
      /enum CommandError \{[\s\S]*SubagentExecutionUnavailable\(String\)/,
    );
  });
});
