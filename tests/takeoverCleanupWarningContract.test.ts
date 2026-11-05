import { describe, expect, test } from "bun:test";

const agentRunsSource = await Bun.file(
  new URL("../src/ipc/agentRuns.ts", import.meta.url),
).text();
const appSource = await Bun.file(new URL("../src/App.tsx", import.meta.url)).text();

/**
 * P9.1 takeover cleanup truth: `agent_run_complete_takeover` returns
 * `cleanupWarning` — non-null means the integrated result is complete but the
 * private workspace was NOT cleanly removed. The frontend must type the
 * payload faithfully, preserve the warning through IPC, and surface it instead
 * of presenting finalization as simply complete.
 */
describe("complete-takeover cleanup warning contract", () => {
  test("the IPC wrapper types cleanupWarning as part of the backend payload", () => {
    expect(agentRunsSource).toContain("cleanupWarning");
    expect(agentRunsSource).toContain("interface CompleteTakeoverResult");
  });

  test("the complete-takeover handler captures the returned warning", () => {
    expect(appSource).toContain("onCleanupWarning(result.cleanupWarning");
    expect(appSource).toContain("Takeover completed, but private workspace cleanup did not finish");
    expect(appSource).not.toContain("message: result.cleanupWarning");
    expect(appSource).toContain("onCleanupWarning={setTakeoverCleanupWarning}");
  });

  test("a non-null warning is rendered as retained-workspace truth, not success", () => {
    expect(appSource).toContain("takeoverCleanupWarning");
  });

  test("the immediate cleanup warning is owned by the run that produced it", () => {
    expect(appSource).toContain("runId: activeRun.sessionId");
    expect(appSource).toContain("takeoverCleanupWarning?.runId === activeRun.sessionId");
  });

  test("the frontend cleanup contract includes the backend disposal binding", () => {
    expect(agentRunsSource).toContain("disposalReason?:");
    expect(agentRunsSource).toContain("resultRevision?:");
  });
});
