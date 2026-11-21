import { expect, test } from "bun:test";
import {
  disposeUiLagFlightRecorder,
  installUiLagFlightRecorder,
  uiLagFlightRecorderStateForTests,
} from "./uiLagFlightRecorder";

test("development recorder disposes timers and animation frames on reload", () => {
  const names = ["window", "document", "PerformanceObserver"] as const;
  const original = names.map((name) => Object.getOwnPropertyDescriptor(globalThis, name));
  const timers: number[] = [];
  const cancelledTimers: number[] = [];
  const cancelledFrames: number[] = [];
  const listeners = new Map<string, () => void>();
  let next = 0;
  try {
    Object.defineProperty(globalThis, "window", {
      configurable: true,
      value: {
        setInterval: () => { const id = ++next; timers.push(id); return id; },
        clearInterval: (id: number) => cancelledTimers.push(id),
        requestAnimationFrame: () => 99,
        cancelAnimationFrame: (id: number) => cancelledFrames.push(id),
        addEventListener: (name: string, callback: () => void) => listeners.set(name, callback),
        removeEventListener: (name: string) => listeners.delete(name),
      },
    });
    Object.defineProperty(globalThis, "document", {
      configurable: true,
      value: { visibilityState: "hidden" },
    });
    Object.defineProperty(globalThis, "PerformanceObserver", {
      configurable: true,
      value: undefined,
    });
    installUiLagFlightRecorder();
    expect(uiLagFlightRecorderStateForTests().installed).toBe(true);
    expect(timers).toHaveLength(2); // event-loop probe and IPC probe
    expect(listeners.has("pagehide")).toBe(true);
    listeners.get("pagehide")?.();
    expect(uiLagFlightRecorderStateForTests().installed).toBe(false);
    expect(listeners.has("pagehide")).toBe(false);
    expect(cancelledTimers).toEqual(timers);
    expect(cancelledFrames).toEqual([99]);
    // A second disposal must not leak or duplicate cleanup.
    disposeUiLagFlightRecorder();
    expect(cancelledTimers).toHaveLength(2);
  } finally {
    disposeUiLagFlightRecorder();
    names.forEach((name, index) => {
      if (original[index]) Object.defineProperty(globalThis, name, original[index]);
      else Reflect.deleteProperty(globalThis, name);
    });
  }
});
