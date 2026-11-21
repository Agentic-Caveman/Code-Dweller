import { describe, expect, mock, test } from "bun:test";

type EventCallback = (value: { payload: Record<string, unknown> }) => void;
let nativeListener: EventCallback | null = null;
let nativeRegistrations = 0;
let nativeUnregistrations = 0;

// Preserve the actual module's other exports: this Bun test process can load
// additional application tests that import once/emit or their event types.
const originalTauriEvents = await import("@tauri-apps/api/event");
mock.module("@tauri-apps/api/event", () => ({
  ...originalTauriEvents,
  listen: async (_name: string, handler: EventCallback) => {
    nativeRegistrations += 1;
    nativeListener = handler;
    return () => {
      nativeUnregistrations += 1;
      nativeListener = null;
    };
  },
}));

const { listenExecutionEvents, executionEventBridgeStats } = await import("./executionStream");
const { useSessionRuntimeStore } = await import("../stores/sessionRuntimeStore");

describe("execution-event fan-out", () => {
  test("one native listener, each consumer once, and precise cleanup", async () => {
    let first = 0;
    let second = 0;
    const initialCount = executionEventBridgeStats().received;
    const a = await listenExecutionEvents(() => { first += 1; });
    const b = await listenExecutionEvents(() => { second += 1; });
    expect(nativeRegistrations).toBe(1);
    expect(executionEventBridgeStats().subscribers).toBe(2);
    expect(nativeListener).not.toBeNull();
    nativeListener?.({ payload: { type: "toolExecuted", sessionId: "session-a" } });
    expect(first).toBe(1);
    expect(second).toBe(1);
    expect(executionEventBridgeStats().received - initialCount).toBe(1);
    a();
    expect(executionEventBridgeStats().subscribers).toBe(1);
    nativeListener?.({ payload: { type: "toolExecuted" } });
    expect(first).toBe(1);
    expect(second).toBe(2);
    b();
    b();
    expect(nativeUnregistrations).toBe(1);
    expect(executionEventBridgeStats().subscribers).toBe(0);

    const c = await listenExecutionEvents(() => {});
    expect(nativeRegistrations).toBe(2);
    c();
    expect(nativeUnregistrations).toBe(2);
  });

  test("high-volume events don't multiply native listeners", async () => {
    let deliveries = 0;
    const stops = await Promise.all(
      Array.from({ length: 13 }, () => listenExecutionEvents(() => { deliveries += 1; })),
    );
    const initialRegistrations = nativeRegistrations;
    const start = executionEventBridgeStats().received;
    for (let i = 0; i < 2_000; i += 1) {
      nativeListener?.({ payload: { type: "toolExecuted", seq: i } });
    }
    expect(nativeRegistrations).toBe(initialRegistrations);
    expect(deliveries).toBe(26_000);
    expect(executionEventBridgeStats().received - start).toBe(2_000);
    stops.forEach((stop) => stop());
    expect(nativeUnregistrations).toBe(initialRegistrations);
  });

  test("an exception in one subscriber cannot starve another", async () => {
    const previousError = console.error;
    let reports = 0;
    console.error = () => { reports += 1; };
    try {
      const fail = await listenExecutionEvents(() => { throw new Error("bad panel"); });
      let received = 0;
      const good = await listenExecutionEvents(() => { received += 1; });
      nativeListener?.({ payload: { type: "toolExecuted" } });
      nativeListener?.({ payload: { type: "toolExecuted" } });
      expect(received).toBe(2);
      expect(reports).toBe(1);
      fail();
      good();
    } finally {
      console.error = previousError;
    }
  });

  test("provider wait events update the owning live chat without closing it", async () => {
    useSessionRuntimeStore.getState().applyEvent({
      sessionId: "test-live-chat",
      requestId: "test-model-request",
      status: "streaming",
    });
    const stop = await listenExecutionEvents(() => {});
    nativeListener?.({
      payload: {
        type: "subscriptionStreamRecovery",
        requestId: "test-model-request",
        result: "waiting",
      },
    });
    expect(useSessionRuntimeStore.getState().bySession["test-live-chat"].status).toBe("waiting_provider");
    nativeListener?.({
      payload: {
        type: "subscriptionStreamRecovery",
        requestId: "test-model-request",
        result: "resuming",
      },
    });
    expect(useSessionRuntimeStore.getState().bySession["test-live-chat"].status).toBe("streaming");
    nativeListener?.({
      payload: {
        type: "providerPassRecovery",
        requestId: "test-model-request",
        result: "waiting",
      },
    });
    expect(useSessionRuntimeStore.getState().bySession["test-live-chat"].status).toBe("waiting_provider");
    nativeListener?.({
      payload: {
        type: "providerPassRecovery",
        requestId: "test-model-request",
        result: "resuming",
      },
    });
    expect(useSessionRuntimeStore.getState().bySession["test-live-chat"].status).toBe("streaming");
    stop();
    useSessionRuntimeStore.getState().resetSession("test-live-chat");
  });
});
