import { beforeEach, describe, expect, mock, test } from "bun:test";

/**
 * Two parent sessions can render their run surfaces at once.
 *
 * The store used to be flat — one `runs` list, one `parentSessionId`, one
 * `loading`, one `lastError` for the whole app — so `load(B)` overwrote A's
 * roster and A's surface silently started showing B's runs. Worse, a slow load
 * for A landing after a fast load for B replaced B's roster with A's.
 */
const listCalls: string[] = [];
const pending = new Map<string, (runs: unknown[]) => void>();

const actualAgentRunsIpc = await import("../ipc/agentRuns");

mock.module("../ipc/agentRuns", () => ({
  ...actualAgentRunsIpc,
  listAgentRuns: (parentSessionId: string) => {
    listCalls.push(parentSessionId);
    return new Promise((resolve) => {
      pending.set(parentSessionId, resolve as (runs: unknown[]) => void);
    });
  },
  listenAgentRunsChanged: async () => () => undefined,
}));

const {
  agentRunRosterFor,
  agentRunsFor,
  resolveRunOwnersFromMainRosters,
  useAgentRunStore,
} = await import("./agentRunStore");
const { focusedSessionId, useSurfaceFocusStore } = await import("./surfaceFocusStore");

function run(parent: string, id: string) {
  return { sessionId: id, run: { parentSessionId: parent, displayName: id, status: "running" } };
}

function settle(parent: string, runs: unknown[]) {
  const resolve = pending.get(parent);
  if (!resolve) throw new Error(`no in-flight load for ${parent}`);
  resolve(runs);
  pending.delete(parent);
}

describe("agent-run rosters are isolated per parent session", () => {
  beforeEach(() => {
    listCalls.length = 0;
    pending.clear();
    useAgentRunStore.setState({ rostersBySession: {} });
    useSurfaceFocusStore.setState({ sessionBySurface: {}, focusedSurfaceId: null });
  });

  test("two simultaneously mounted parents keep independent rosters", async () => {
    const loadA = useAgentRunStore.getState().load("parent-a");
    const loadB = useAgentRunStore.getState().load("parent-b");
    expect(listCalls).toEqual(["parent-a", "parent-b"]);

    settle("parent-a", [run("parent-a", "run-a1")]);
    settle("parent-b", [run("parent-b", "run-b1"), run("parent-b", "run-b2")]);
    await Promise.all([loadA, loadB]);

    const state = useAgentRunStore.getState();
    expect(agentRunsFor(state, "parent-a").map((r) => r.sessionId)).toEqual(["run-a1"]);
    expect(agentRunsFor(state, "parent-b").map((r) => r.sessionId)).toEqual(["run-b1", "run-b2"]);
  });

  test("load(B) cannot overwrite runsFor(A)", async () => {
    const loadA = useAgentRunStore.getState().load("own-a");
    settle("own-a", [run("own-a", "keep-me")]);
    await loadA;

    const loadB = useAgentRunStore.getState().load("own-b");
    settle("own-b", [run("own-b", "other")]);
    await loadB;

    const state = useAgentRunStore.getState();
    expect(agentRunsFor(state, "own-a").map((r) => r.sessionId)).toEqual(["keep-me"]);
    expect(agentRunsFor(state, "own-b").map((r) => r.sessionId)).toEqual(["other"]);
  });

  test("a slow load for A landing after B does not replace B's roster", async () => {
    const loadA = useAgentRunStore.getState().load("slow-a");
    const loadB = useAgentRunStore.getState().load("fast-b");

    // B answers first, then A's older request finally lands.
    settle("fast-b", [run("fast-b", "b-run")]);
    await loadB;
    settle("slow-a", [run("slow-a", "a-run")]);
    await loadA;

    const state = useAgentRunStore.getState();
    expect(agentRunsFor(state, "fast-b").map((r) => r.sessionId)).toEqual(["b-run"]);
    expect(agentRunsFor(state, "slow-a").map((r) => r.sessionId)).toEqual(["a-run"]);
  });

  test("loading and error state are per parent, not shared", async () => {
    const loadA = useAgentRunStore.getState().load("err-a");
    useAgentRunStore.getState().load("err-b");

    // A is still in flight while B is loading too.
    expect(agentRunRosterFor(useAgentRunStore.getState(), "err-a").loading).toBe(true);
    expect(agentRunRosterFor(useAgentRunStore.getState(), "err-b").loading).toBe(true);

    settle("err-a", [run("err-a", "a1")]);
    await loadA;

    // A finished; B is untouched and still loading.
    expect(agentRunRosterFor(useAgentRunStore.getState(), "err-a").loading).toBe(false);
    expect(agentRunRosterFor(useAgentRunStore.getState(), "err-b").loading).toBe(true);
  });

  test("a parent with no roster reads as empty with a stable identity", () => {
    const state = useAgentRunStore.getState();
    expect(agentRunsFor(state, "never-loaded")).toEqual([]);
    expect(agentRunsFor(state, "never-loaded")).toBe(agentRunsFor(state, "also-never"));
  });

  test("worker focus cannot retarget the parent workspace roster", () => {
    useAgentRunStore.setState({
      rostersBySession: {
        "parent-a": { runs: [run("parent-a", "parent-child") as never], loading: false, lastError: null },
        "worker-b": { runs: [run("worker-b", "worker-child") as never], loading: false, lastError: null },
      },
    });
    const routing = useSurfaceFocusStore.getState();
    routing.setSurfaceSession("surface-1", "parent-a");
    routing.setSurfaceSession("run:worker-b", "worker-b");
    routing.focusSurface("run:worker-b");

    const parentSessionId = useSurfaceFocusStore.getState().sessionBySurface["surface-1"] ?? null;
    expect(focusedSessionId()).toBe("worker-b");
    expect(agentRunsFor(useAgentRunStore.getState(), parentSessionId).map((entry) => entry.sessionId)).toEqual(["parent-child"]);
    expect(agentRunsFor(useAgentRunStore.getState(), focusedSessionId()).map((entry) => entry.sessionId)).toEqual(["worker-child"]);
  });

  test("restored run owners are searched only through proven Main parent rosters", async () => {
    const resolving = resolveRunOwnersFromMainRosters(["run-3"], ["parent-a", "parent-b"]);
    expect(listCalls).toEqual(["parent-a"]);

    settle("parent-a", [run("parent-a", "run-a")]);
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(listCalls).toEqual(["parent-a", "parent-b"]);

    settle("parent-b", [run("parent-b", "run-3")]);
    const resolved = await resolving;

    expect(listCalls).toEqual(["parent-a", "parent-b"]);
    expect(listCalls).not.toContain("run-3");
    expect(resolved.get("run-3")?.run.parentSessionId).toBe("parent-b");
    expect(resolved.get("run-3")?.sessionId).toBe("run-3");
    expect(useAgentRunStore.getState().rostersBySession["run-3"]).toBeUndefined();
  });

  test("an unresolved owner cannot trigger duplicate roster IPC during or after hydration", async () => {
    const first = resolveRunOwnersFromMainRosters(["unknown-run"], ["parent-a"]);
    const parallel = resolveRunOwnersFromMainRosters(["unknown-run"], ["parent-a"]);
    expect(listCalls).toEqual(["parent-a"]);
    settle("parent-a", []);
    await Promise.all([first, parallel]);

    for (let effect = 0; effect < 100; effect += 1) {
      const resolved = await resolveRunOwnersFromMainRosters(["unknown-run"], ["parent-a"]);
      expect(resolved.size).toBe(0);
    }
    expect(listCalls).toEqual(["parent-a"]);
  });

  test("a stale unproven cached roster cannot establish restored run ownership", async () => {
    useAgentRunStore.setState({
      rostersBySession: {
        "stale-run-parent": {
          runs: [run("stale-run-parent", "run-3") as never],
          loading: false,
          lastError: null,
        },
      },
    });

    const resolving = resolveRunOwnersFromMainRosters(["run-3"], ["parent-b"]);
    expect(listCalls).toEqual(["parent-b"]);
    settle("parent-b", [run("parent-b", "run-3")]);
    const resolved = await resolving;

    expect(resolved.get("run-3")?.run.parentSessionId).toBe("parent-b");
    expect(listCalls).not.toContain("stale-run-parent");
  });
});
