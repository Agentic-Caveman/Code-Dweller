import { describe, expect, test } from "vitest";
import { failedSharedTakeoverChildren, takeoverActionErrorGroupId } from "./takeoverRecovery";
import type { AgentRunSession, TakeoverDependencyBlocker } from "../ipc/agentRuns";

describe("takeover error and failed-child projection", () => {
  test("one error belongs to one active takeover tile, never all groups", () => {
    const groups = [
      { group: { id: "main-left", activeId: "m", tabs: [{ id: "m", kind: "main", resourceId: "main-session" }] } },
      { group: { id: "takeover-right", activeId: "w", tabs: [{ id: "w", kind: "subagent", resourceId: "coding-5" }] } },
      { group: { id: "mirrored-takeover", activeId: "w2", tabs: [{ id: "w2", kind: "subagent", resourceId: "coding-5" }] } },
    ];
    expect(takeoverActionErrorGroupId(groups, "coding-5")).toBe("takeover-right");
    expect(takeoverActionErrorGroupId(groups, "unknown-run")).toBeNull();
    expect(takeoverActionErrorGroupId(groups, null)).toBeNull();
  });

  test("only failed/stopped shared dependents show settlement actions", () => {
    const make = (id: string, status: AgentRunSession["run"]["status"]) => ({
      sessionId: id, run: { status },
    }) as AgentRunSession;
    const runs = [make("coding-5", "taken_over"), make("generalist-1", "failed"),
      make("unrelated-failed", "failed"), make("reviewable", "ready_for_review"),
      make("stopped-reviewer", "stopped")];
    const blockers: TakeoverDependencyBlocker[] = [
      { kind: "shared_member", ownerSessionId: "generalist-1", detail: "shared member attached" },
      { kind: "pending_shared_result", ownerSessionId: "generalist-1", detail: "result pending" },
      { kind: "pending_private_result", ownerSessionId: "unrelated-failed", detail: "private result" },
      { kind: "shared_member", ownerSessionId: "reviewable", detail: "still reviewing" },
      { kind: "shared_member", ownerSessionId: "stopped-reviewer", detail: "paused member" },
    ];
    expect(failedSharedTakeoverChildren(runs, blockers, "coding-5").map((r) => r.sessionId))
      .toEqual(["generalist-1", "stopped-reviewer"]);
  });
});
