import { describe, expect, test } from "bun:test";
import { createRefreshQueue } from "./refreshQueue";

function deferred() {
  let resolve!: () => void;
  const promise = new Promise<void>((done) => { resolve = done; });
  return { promise, resolve };
}

describe("refresh request coalescing", () => {
  test("duplicate reads share a result while different owners stay independent", async () => {
    const queue = createRefreshQueue();
    const gate = deferred();
    let aReads = 0;
    let bReads = 0;
    const readA = async () => { aReads++; await gate.promise; };
    const a = queue("a", readA);
    const duplicate = queue("a", readA);
    await queue("b", async () => { bReads++; });
    gate.resolve();
    await Promise.all([a, duplicate]);
    expect(aReads).toBe(1);
    expect(bReads).toBe(1);
  });

  test("a burst arriving during a snapshot gets one fresh pass without overlap", async () => {
    const queue = createRefreshQueue();
    const started = deferred();
    const gate = deferred();
    let source = "old";
    let snapshot = "";
    let reads = 0;
    let active = 0;
    let maxActive = 0;
    const read = async () => {
      reads++;
      maxActive = Math.max(maxActive, ++active);
      const captured = source;
      started.resolve();
      await gate.promise;
      snapshot = captured;
      active--;
    };
    const first = queue("workspace", read, true);
    await started.promise;
    source = "new";
    const burst = Array.from({ length: 20 }, () => queue("workspace", read, true));
    gate.resolve();
    await Promise.all([first, ...burst]);
    expect(snapshot).toBe("new");
    expect(reads).toBe(2);
    expect(maxActive).toBe(1);
  });

  test("a failed request does not poison future refreshes", async () => {
    const queue = createRefreshQueue();
    await expect(queue("a", async () => { throw new Error("offline"); })).rejects.toThrow("offline");
    let snapshot = "";
    await queue("a", async () => { snapshot = "recovered"; });
    expect(snapshot).toBe("recovered");
  });
});
