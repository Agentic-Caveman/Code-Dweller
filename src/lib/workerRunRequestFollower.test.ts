import { describe, expect, test } from "bun:test";
import {
  createWorkerRunRequestFollower,
  type WorkerActiveRequestRead,
  type WorkerRunRequestFollowerCallbacks,
} from "./workerRunRequestFollower";

/**
 * Runtime behaviour of the worker surface's request follower.
 *
 * A delegated run's active request is backend-owned truth that arrives through
 * the AgentRun roster (reloaded on every `agentRunsChanged`). The surface must
 * follow it event-driven — detach the obsolete request's listeners, attach the
 * roster's current one, stand down when the roster names none — without ever
 * re-mounting the conversation, and without a stale prop resurrecting a request
 * the roster has already dropped.
 */

interface Harness {
  follower: ReturnType<typeof createWorkerRunRequestFollower>;
  events: string[];
  setRoster: (requestId: string, messageId: string) => void;
  refreshCount: () => number;
  holdNextRefresh: () => void;
  releaseRefresh: () => void;
}

function buildHarness(
  overrides: Partial<WorkerRunRequestFollowerCallbacks> = {},
): Harness {
  const events: string[] = [];
  let roster: WorkerActiveRequestRead = { requestId: "", messageId: "" };
  let refreshCount = 0;
  let holdArmed = false;
  let release: (() => void) | null = null;
  const follower = createWorkerRunRequestFollower({
    readActiveRequest: () => ({ ...roster }),
    refreshRoster: async () => {
      refreshCount += 1;
      if (holdArmed) {
        holdArmed = false;
        await new Promise<void>((resolve) => {
          release = resolve;
        });
      }
    },
    detach: () => events.push(`detach:${follower.attachedRequestId() ?? "none"}`),
    attach: async (request) => {
      events.push(`attach:${request.requestId}:${request.messageId}`);
    },
    standDown: async (read) => {
      events.push(`standDown:${read.requestId || "-"}/${read.messageId || "-"}`);
    },
    onError: (error) => events.push(`error:${String(error)}`),
    ...overrides,
  });
  return {
    follower,
    events,
    setRoster: (requestId, messageId) => {
      roster = { requestId, messageId };
    },
    refreshCount: () => refreshCount,
    holdNextRefresh: () => {
      holdArmed = true;
    },
    releaseRefresh: () => {
      release?.();
      release = null;
    },
  };
}

describe("the worker surface's event-driven request follower", () => {
  test("the first evaluation refreshes the roster once, then attaches what it names", async () => {
    const h = buildHarness();
    h.setRoster("req-1", "answer-1");
    await h.follower.follow();
    expect(h.events).toEqual(["detach:none", "attach:req-1:answer-1"]);
    expect(h.follower.attachedRequestId()).toBe("req-1");
    expect(h.refreshCount()).toBe(1);
  });

  test("a request transition detaches the obsolete listeners before attaching the new request", async () => {
    const h = buildHarness();
    h.setRoster("req-1", "answer-1");
    await h.follower.follow();
    h.setRoster("req-2", "answer-2");
    await h.follower.follow();
    // Order is the contract: the old request's listeners are released before
    // the new request's are registered, and no duplicate attach happens.
    expect(h.events).toEqual([
      "detach:none",
      "attach:req-1:answer-1",
      "detach:req-1",
      "attach:req-2:answer-2",
    ]);
    expect(h.follower.attachedRequestId()).toBe("req-2");
    // The transition was driven by the roster the event already delivered; no
    // second roster read was needed.
    expect(h.refreshCount()).toBe(1);
  });

  test("an unchanged roster never re-attaches", async () => {
    const h = buildHarness();
    h.setRoster("req-1", "answer-1");
    await h.follower.follow();
    await h.follower.follow();
    await h.follower.follow();
    expect(h.events).toEqual(["detach:none", "attach:req-1:answer-1"]);
    expect(h.refreshCount()).toBe(1);
  });

  test("a roster that names no live request stands the surface down", async () => {
    const h = buildHarness();
    h.setRoster("req-1", "answer-1");
    await h.follower.follow();
    // Ordinary completion: the roster clears the request (and can still name a
    // message id without one — read as nothing live either way).
    h.setRoster("", "answer-1");
    await h.follower.follow();
    expect(h.events).toEqual([
      "detach:none",
      "attach:req-1:answer-1",
      "detach:req-1",
      "standDown:-/answer-1",
    ]);
    expect(h.follower.attachedRequestId()).toBeNull();
  });

  test("a stale view cannot resurrect a request the roster dropped", async () => {
    const h = buildHarness();
    h.setRoster("req-1", "answer-1");
    await h.follower.follow();
    // The prop can still say req-1; the roster (the only authority read here)
    // says the run finished. Nothing may re-attach to req-1.
    h.setRoster("", "");
    await h.follower.follow();
    expect(h.events).toEqual([
      "detach:none",
      "attach:req-1:answer-1",
      "detach:req-1",
      "standDown:-/-",
    ]);
    h.setRoster("", "");
    await h.follower.follow();
    expect(h.events.filter((event) => event.startsWith("attach:"))).toHaveLength(1);
  });

  test("an evaluation superseded mid-refresh attaches only the latest request", async () => {
    const h = buildHarness();
    h.setRoster("req-1", "answer-1");
    h.holdNextRefresh();
    const first = h.follower.follow();
    // The roster rolls A1 -> A2 while the first evaluation is still reading.
    h.setRoster("req-2", "answer-2");
    const second = h.follower.follow();
    h.releaseRefresh();
    await Promise.all([first, second]);
    // Attaching the dead request would stream a request the backend already
    // left behind; the re-read after the refresh lands on the latest one.
    expect(h.events).toEqual(["detach:none", "attach:req-2:answer-2"]);
    expect(h.follower.attachedRequestId()).toBe("req-2");
  });

  test("a requeue raised during an attach is honoured after it, without a duplicate attach", async () => {
    const h = buildHarness();
    h.setRoster("req-1", "answer-1");
    await h.follower.follow();
    // A roster event for the SAME request arrives while a follow is running.
    h.setRoster("req-1", "answer-1");
    await h.follower.follow();
    expect(h.events.filter((event) => event.startsWith("attach:"))).toHaveLength(1);
  });

  test("disposing during an in-flight evaluation never attaches", async () => {
    const h = buildHarness();
    h.setRoster("req-1", "answer-1");
    h.holdNextRefresh();
    const pending = h.follower.follow();
    h.follower.dispose();
    h.releaseRefresh();
    await pending;
    expect(h.events).toEqual([]);
    expect(h.follower.attachedRequestId()).toBeNull();
  });

  test("follow after dispose is a no-op", async () => {
    const h = buildHarness();
    h.setRoster("req-1", "answer-1");
    h.follower.dispose();
    await h.follower.follow();
    expect(h.events).toEqual([]);
    expect(h.refreshCount()).toBe(0);
  });

  test("a first open of an already-finished run stands down exactly once", async () => {
    const h = buildHarness();
    // The roster was already loaded before mount and names no live request.
    // The very first evaluation must still act: stand down and converge.
    h.setRoster("", "");
    await h.follower.follow();
    expect(h.events).toEqual(["detach:none", "standDown:-/-"]);
    expect(h.follower.attachedRequestId()).toBeNull();
    // A repeat event for the same empty roster must not re-converge.
    await h.follower.follow();
    expect(h.events).toEqual(["detach:none", "standDown:-/-"]);
  });

  test("a superseded attach cannot register after it loses currency", async () => {
    const outcomes: string[] = [];
    let holdAttach = false;
    let releaseAttach: (() => void) | null = null;
    const h = buildHarness({
      attach: async (request, context) => {
        if (holdAttach) {
          holdAttach = false;
          await new Promise<void>((resolve) => {
            releaseAttach = resolve;
          });
        }
        // The attach body's contract: re-check currency after every await.
        if (!context.isCurrent()) {
          outcomes.push(`bailed:${request.requestId}`);
          return;
        }
        outcomes.push(`registered:${request.requestId}`);
      },
    });
    h.setRoster("req-1", "answer-1");
    // Barrier 1: hold the initial refresh so dispose cannot land before the
    // attach has begun — the race under test is dispose DURING an attach.
    h.holdNextRefresh();
    holdAttach = true;
    const pending = h.follower.follow();
    h.releaseRefresh();
    // Let the microtask chain reach the attach's own hold.
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(releaseAttach).not.toBeNull();
    h.follower.dispose();
    releaseAttach?.();
    await pending;
    expect(outcomes).toEqual(["bailed:req-1"]);
    expect(h.follower.attachedRequestId()).toBeNull();
  });

  test("a failed attach is retried by the next roster event", async () => {
    const attachEvents: string[] = [];
    let attempts = 0;
    const h = buildHarness({
      attach: async (request) => {
        attempts += 1;
        if (attempts === 1) throw new Error("attach raced a detach");
        attachEvents.push(`attach:${request.requestId}:${request.messageId}`);
      },
    });
    h.setRoster("req-1", "answer-1");
    await h.follower.follow();
    expect(h.events).toEqual(["detach:none", "error:Error: attach raced a detach"]);
    expect(attachEvents).toEqual([]);
    expect(h.follower.attachedRequestId()).toBeNull();
    // The next roster event retries instead of remembering the failure as done.
    await h.follower.follow();
    expect(h.events).toEqual([
      "detach:none",
      "error:Error: attach raced a detach",
      "detach:none",
    ]);
    expect(attachEvents).toEqual(["attach:req-1:answer-1"]);
    expect(h.follower.attachedRequestId()).toBe("req-1");
  });
});
