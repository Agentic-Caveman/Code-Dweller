import { expect, test } from "bun:test";
import { acquireEventListener, releaseEventListeners } from "./eventListenerAcquisition";
import type { UnlistenFn } from "@tauri-apps/api/event";

test("partial callback registration is rolled back without starting an incomplete stream", async () => {
  const owned: UnlistenFn[] = [];
  let stopped = 0;
  let thirdRegistered = 0;
  await acquireEventListener(owned, async () => () => { stopped += 1; });
  try {
    await acquireEventListener(owned, async () => {
      throw new Error("Tauri registration failed");
    });
    thirdRegistered += 1;
  } catch (error) {
    expect(String(error)).toContain("Tauri registration failed");
    releaseEventListeners(owned);
  }
  expect(stopped).toBe(1);
  expect(owned).toHaveLength(0);
  expect(thirdRegistered).toBe(0);
});

test("one cleanup exception does not leak any remaining registered callbacks", async () => {
  const owned: UnlistenFn[] = [];
  let stopped = 0;
  await acquireEventListener(owned, async () => () => { throw new Error("stale callback"); });
  await acquireEventListener(owned, async () => () => { stopped += 1; });
  releaseEventListeners(owned);
  expect(stopped).toBe(1);
  expect(owned).toHaveLength(0);
});
