import { describe, expect, test } from "bun:test";
import {
  createWorkerTranscriptDeltaClient,
  WORKER_TRANSCRIPT_DELTA_MAX_BYTES,
  type WorkerTranscriptDeltaPage,
} from "./workerTranscriptDelta";

/**
 * Runtime behaviour of the renderer's half of the bounded transcript delta.
 *
 * The backend diffs by per-message fingerprint, pages by bytes, and tags every
 * record with its position in the FULL durable transcript. This client must:
 *
 *  - walk the pages with a request manifest and knownRevision FROZEN at walk
 *    start (the backend's cursor indexes into the changed list computed against
 *    the manifest that was SENT — mutating it mid-walk skips records);
 *  - commit the manifest only after a complete walk;
 *  - recover from cursor invalidation by restarting with the walk-start
 *    manifest AND walk-start revision (adopting the page's fresh revision
 *    would short-circuit the backend to an empty delta);
 *  - coalesce a burst into one drain that delivers the UNION of every walk's
 *    records to every joiner — a follow-up walk's records are never committed
 *    and dropped.
 */

interface FakeBackend {
  revision: number;
  messages: { id: string; content: string }[];
  /** Serialized size charged per message, to force pagination. */
  bytesPerMessage: number;
  /** When set, a continuation page reports `full` this many times. */
  invalidateCursors: number;
  calls: { knownRevision: number | null; knownCount: number; cursor: string | null }[];
}

function fingerprintOf(backend: FakeBackend, id: string, content: string): string {
  // Stand-in for the backend's FNV hash: deterministic per (id, content).
  return `${id}:${content.length}`;
}

function makePage(
  backend: FakeBackend,
  knownRevision: number | null,
  known: Map<string, string>,
  cursor: string | null,
): WorkerTranscriptDeltaPage {
  backend.calls.push({ knownRevision, knownCount: known.size, cursor });
  const startIndex = cursor ? Number((JSON.parse(cursor) as { index: number }).index) : 0;
  const changedWithIndex = backend.messages
    .map((message, index) => ({ message, index }))
    .filter(
      ({ message }) =>
        known.get(message.id) !== fingerprintOf(backend, message.id, message.content),
    );
  const perPage = Math.max(1, Math.floor(1000 / backend.bytesPerMessage));
  const meta = {
    updatedAt: "2026-01-01T00:00:00Z",
    workspaceRoot: null,
    workspaceSelection: null,
    activeTakeoverRunId: null,
  };
  // Cursor invalidation: the file moved on between pages, so the backend
  // restarts the walk from index 0 against the fresh revision.
  if (cursor !== null && backend.invalidateCursors > 0) {
    backend.invalidateCursors -= 1;
    return {
      revision: backend.revision,
      messages: changedWithIndex.slice(0, perPage).map(({ message }) => ({ ...message })),
      indexes: changedWithIndex.slice(0, perPage).map(({ index }) => index),
      fingerprints: changedWithIndex
        .slice(0, perPage)
        .map(({ message }) => ({
          id: message.id,
          fingerprint: fingerprintOf(backend, message.id, message.content),
        })),
      nextCursor: changedWithIndex.length > perPage
        ? JSON.stringify({ v: 1, revision: backend.revision, index: perPage })
        : null,
      full: true,
      meta,
    };
  }
  const page = changedWithIndex.slice(startIndex, startIndex + perPage);
  const nextIndex = startIndex + page.length;
  return {
    revision: backend.revision,
    messages: page.map(({ message }) => ({ ...message })),
    indexes: page.map(({ index }) => index),
    fingerprints: page.map(({ message }) => ({
      id: message.id,
      fingerprint: fingerprintOf(backend, message.id, message.content),
    })),
    nextCursor: nextIndex < changedWithIndex.length
      ? JSON.stringify({ v: 1, revision: backend.revision, index: nextIndex })
      : null,
    full: false,
    meta,
  };
}

function clientOver(backend: FakeBackend) {
  return createWorkerTranscriptDeltaClient(async (request) => {
    const known = new Map(request.known.map((entry) => [entry.id, entry.fingerprint]));
    return makePage(backend, request.knownRevision, known, request.cursor);
  });
}

describe("the worker transcript delta client", () => {
  test("the first walk pages through the whole transcript with a FROZEN manifest", async () => {
    const backend: FakeBackend = {
      revision: 3,
      messages: Array.from({ length: 5 }, (_, index) => ({
        id: `m${index}`,
        content: "x".repeat(10),
      })),
      bytesPerMessage: 300,
      invalidateCursors: 0,
      calls: [],
    };
    const client = clientOver(backend);
    const outcome = await client.converge("run-1");
    expect(outcome.kind).toBe("delta");
    if (outcome.kind !== "delta") return;
    // Every record, with its durable transcript index.
    expect(outcome.entries).toHaveLength(5);
    expect(outcome.entries.map((entry) => entry.index)).toEqual([0, 1, 2, 3, 4]);
    expect(outcome.revision).toBe(3);
    // Bounded pages: 300 bytes each against a 1000-byte budget → 3 per page.
    expect(backend.calls.map((call) => call.cursor)).toEqual([
      null,
      '{"v":1,"revision":3,"index":3}',
    ]);
    // The manifest sent on the continuation page is the WALK-START manifest
    // (empty), not one grown by the first page — growing it would shrink the
    // backend's changed list under the cursor and skip the remaining records.
    expect(backend.calls[1]?.knownCount).toBe(0);
    // knownRevision stays at the walk-start value on every page, so the
    // backend never short-circuits a continuation to an empty delta.
    expect(backend.calls.every((call) => call.knownRevision === null)).toBe(true);

    // A second converge with nothing changed costs one short-circuit call.
    backend.calls.length = 0;
    const second = await client.converge("run-1");
    expect(second.kind).toBe("delta");
    if (second.kind !== "delta") return;
    expect(second.entries).toHaveLength(0);
    expect(backend.calls).toHaveLength(1);
    expect(backend.calls[0]?.knownCount).toBe(5);
    expect(backend.calls[0]?.knownRevision).toBe(3);
  });

  test("a changed message is re-sent by id with its durable index", async () => {
    const backend: FakeBackend = {
      revision: 2,
      messages: [
        { id: "m1", content: "settled" },
        { id: "m2", content: "grew" },
      ],
      bytesPerMessage: 10,
      invalidateCursors: 0,
      calls: [],
    };
    const client = clientOver(backend);
    await client.converge("run-1");
    // The turn committed more content under the SAME stable id.
    backend.messages[1] = { id: "m2", content: "grew and finished" };
    backend.revision = 3;
    backend.calls.length = 0;
    const outcome = await client.converge("run-1");
    expect(outcome.kind).toBe("delta");
    if (outcome.kind !== "delta") return;
    expect(outcome.entries).toHaveLength(1);
    expect(outcome.entries[0]).toMatchObject({
      index: 1,
      message: { id: "m2", content: "grew and finished" },
    });
    expect(backend.calls[0]?.knownCount).toBe(2);
  });

  test("cursor invalidation restarts with the walk-start revision, without losing messages", async () => {
    const backend: FakeBackend = {
      revision: 4,
      messages: Array.from({ length: 4 }, (_, index) => ({
        id: `m${index}`,
        content: "y".repeat(10),
      })),
      bytesPerMessage: 300,
      invalidateCursors: 1,
      calls: [],
    };
    const client = clientOver(backend);
    const outcome = await client.converge("run-1");
    expect(outcome.kind).toBe("delta");
    if (outcome.kind !== "delta") return;
    // The invalidated continuation restarted from index 0; the union still
    // covers every message exactly once, at its durable index.
    expect(outcome.entries).toHaveLength(4);
    expect(outcome.entries.map((entry) => entry.index)).toEqual([0, 1, 2, 3]);
    // The restart page was fetched with the walk-start revision (null) and the
    // walk-start manifest (empty) — NOT the page's fresh revision, which would
    // have short-circuited the backend to an empty delta.
    expect(backend.calls.some((call) => call.cursor === null && call.knownCount === 0)).toBe(true);
    expect(backend.calls.every((call) => call.knownRevision === null)).toBe(true);
  });

  test("a burst coalesces into one drain whose follow-up walk is DELIVERED, not discarded", async () => {
    const backend: FakeBackend = {
      revision: 1,
      messages: [{ id: "m1", content: "one" }],
      bytesPerMessage: 10,
      invalidateCursors: 0,
      calls: [],
    };
    let gate: (() => void) | null = null;
    const held = new Promise<void>((resolve) => {
      gate = resolve;
    });
    const client = createWorkerTranscriptDeltaClient(async (request) => {
      // Hold the FIRST fetch so the burst arrives while the drain is walking.
      if (backend.calls.length === 0) await held;
      const known = new Map(request.known.map((entry) => [entry.id, entry.fingerprint]));
      return makePage(backend, request.knownRevision, known, request.cursor);
    });
    const first = client.converge("run-1");
    const second = client.converge("run-1");
    const third = client.converge("run-1");
    gate?.();
    // The backend grows between walk 1 and the follow-up walk: a record the
    // burst produced. The old bug committed it to the manifest and dropped it.
    backend.messages.push({ id: "m2", content: "arrived during the burst" });
    backend.revision = 2;
    const [a, b, c] = await Promise.all([first, second, third]);
    // The drain ran exactly two walks: the original and the one rerun.
    expect(backend.calls).toHaveLength(2);
    for (const outcome of [a, b, c]) {
      expect(outcome.kind).toBe("delta");
      if (outcome.kind !== "delta") continue;
      // EVERY joiner receives the union of both walks — the follow-up walk's
      // record is delivered, never silently committed-and-dropped.
      const ids = outcome.entries.map((entry) => (entry.message as { id: string }).id);
      expect(ids).toContain("m1");
      expect(ids).toContain("m2");
    }
    expect(a).toEqual(b);
    expect(b).toEqual(c);
  });

  test("a backend without the delta command reports unavailable once", async () => {
    const client = createWorkerTranscriptDeltaClient(async () => {
      throw new Error("command load_session_transcript_delta not found");
    });
    const outcome = await client.converge("run-1");
    expect(outcome).toEqual({ kind: "unavailable" });
    // Latched: later triggers do not retry the missing command.
    const again = await client.converge("run-1");
    expect(again).toEqual({ kind: "unavailable" });
  });

  test("a transient failure propagates and the next event retries the delta", async () => {
    const backend: FakeBackend = {
      revision: 1,
      messages: [{ id: "m1", content: "one" }],
      bytesPerMessage: 10,
      invalidateCursors: 0,
      calls: [],
    };
    let failNext = true;
    const client = createWorkerTranscriptDeltaClient(async (request) => {
      if (failNext) {
        failNext = false;
        throw new Error("session file temporarily locked");
      }
      const known = new Map(request.known.map((entry) => [entry.id, entry.fingerprint]));
      return makePage(backend, request.knownRevision, known, request.cursor);
    });
    // The transient failure propagates — no unavailable latch, no fallback.
    await expect(client.converge("run-1")).rejects.toThrow("session file temporarily locked");
    // The next event retries the delta and succeeds: recovery is not starved.
    const outcome = await client.converge("run-1");
    expect(outcome.kind).toBe("delta");
    if (outcome.kind !== "delta") return;
    expect(outcome.entries).toHaveLength(1);
  });

  test("the page budget matches the backend default", () => {
    expect(WORKER_TRANSCRIPT_DELTA_MAX_BYTES).toBe(256 * 1024);
  });
});
