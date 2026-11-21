import { expect, test } from "bun:test";
import { usePlanArtifactStore } from "./planArtifactStore";

test("unrelated execution events do not update plan state or notify subscribers", () => {
  let notifications = 0;
  const unlisten = usePlanArtifactStore.subscribe(() => { notifications += 1; });
  const before = usePlanArtifactStore.getState();
  const record = before.recordWriteEvent;
  for (let i = 0; i < 2_000; i += 1) {
    record("session-1", { type: "inferenceToken", seq: i });
  }
  expect(notifications).toBe(0);
  expect(usePlanArtifactStore.getState()).toBe(before);
  unlisten();
});
