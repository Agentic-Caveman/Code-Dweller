import { beforeEach, describe, expect, it } from "bun:test";
import type { FlintCapabilityRequest } from "../ipc/flint";
import { useFlintCapabilityStore } from "./flintCapabilityStore";

function request(
  detail: string,
  kind: FlintCapabilityRequest["kind"] = "new",
  command = "rtk",
  requestId?: string,
): FlintCapabilityRequest {
  return {
    command,
    category: "other",
    risk: "process_execution",
    kind,
    detail,
    requestId,
  };
}

describe("Flint capability request queue", () => {
  beforeEach(() => {
    useFlintCapabilityStore.setState({ requests: [] });
  });

  it("keeps a newer same-command request when the older card settles", () => {
    const first = request("first");
    const revalidated = request("changed after grant", "changed");
    const store = useFlintCapabilityStore.getState();

    store.enqueue(first);
    useFlintCapabilityStore.getState().enqueue(revalidated);

    expect(useFlintCapabilityStore.getState().requests).toEqual([revalidated]);

    // The first card's async grant/deny handler can finish after revalidation
    // emitted the replacement. Its stale settlement must not erase the new card.
    useFlintCapabilityStore.getState().remove(first);
    expect(useFlintCapabilityStore.getState().requests).toEqual([revalidated]);

    useFlintCapabilityStore.getState().remove(revalidated);
    expect(useFlintCapabilityStore.getState().requests).toEqual([]);
  });

  it("clears only the program card whose backend waiter timed out or was cancelled", () => {
    const first = request("first", "new", "node-one", "flintcap-one");
    const second = request("second", "new", "node-two", "flintcap-two");
    useFlintCapabilityStore.getState().enqueue(first);
    useFlintCapabilityStore.getState().enqueue(second);

    useFlintCapabilityStore.getState().removeByRequestId("flintcap-one");

    expect(useFlintCapabilityStore.getState().requests).toEqual([second]);
  });
});
