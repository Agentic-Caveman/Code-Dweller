import { expect, mock, test } from "bun:test";

const persisted: unknown[] = [];
mock.module("@tauri-apps/api/core", () => ({
  invoke: async (name: string, args: { sample: unknown }) => {
    if (name !== "ui_lag_diagnostics_record") throw new Error("unexpected command: " + name);
    persisted.push(args.sample);
  },
}));

const benchmark = await import("./uiPerformanceBenchmark");

test("same recorder accumulates idle and workload statistics and writes one bounded JSON report", async () => {
  const originalDocument = Object.getOwnPropertyDescriptor(globalThis, "document");
  const originalWindow = Object.getOwnPropertyDescriptor(globalThis, "window");
  Object.defineProperty(globalThis, "document", { configurable: true, value: { visibilityState: "visible" } });
  Object.defineProperty(globalThis, "window", {
    configurable: true,
    value: { innerWidth: 1650, innerHeight: 920, devicePixelRatio: 1.5 },
  });
  try {
    expect(benchmark.startUiPerformanceBenchmark("before-experimental")).toBe(true);
    expect(benchmark.startUiPerformanceBenchmark("after-dev")).toBe(false);
    benchmark.benchmarkIpcPing(72, 19, 53);
    benchmark.benchmarkIpcPing(133, 25, 108);
    benchmark.benchmarkInvoke(52, true);
    benchmark.benchmarkActivity("executionEvent", 1);
    benchmark.benchmarkActivity("executionEvent", 2);
    benchmark.benchmarkActivity("visualFlush", 2);
    benchmark.benchmarkSubscribers(5);
    benchmark.benchmarkEventLoopDelay(300);
    benchmark.benchmarkLongTask(90);
    benchmark.benchmarkFrame(1000);
    benchmark.benchmarkFrame(1017);
    benchmark.benchmarkFrame(1095);
    expect(benchmark.advanceUiPerformanceBenchmark()).toBe(true);
    expect(benchmark.advanceUiPerformanceBenchmark()).toBe(false);
    benchmark.benchmarkIpcPing(650, 500, 150);
    benchmark.benchmarkActivity("inferenceToken", 1);
    benchmark.benchmarkInvoke(250, false);
    const report = await benchmark.finishUiPerformanceBenchmark() as {
      type: string; label: string; phases: Array<{
        phase: string; eventCounts: Record<string, number>;
        timingsMs: Record<string, { samples: number; p95Ms: number; over250Ms: number }>;
        frameGapsOver34Ms: number; activeSubscribersPeak: number | null;
        ipcFailures: number;
      }>;
    };
    expect(report.type).toBe("performanceBenchmark");
    expect(report.label).toBe("before-experimental");
    expect(report.phases.map((phase) => phase.phase)).toEqual(["idle", "work"]);
    expect(report.phases[0].timingsMs.ipcRoundTrips.samples).toBe(2);
    expect(report.phases[0].eventCounts.executionEvent).toBe(2);
    expect(report.phases[0].frameGapsOver34Ms).toBe(1);
    expect(report.phases[0].activeSubscribersPeak).toBe(5);
    expect(report.phases[1].timingsMs.ipcRoundTrips.over250Ms).toBe(1);
    expect(report.phases[1].eventCounts.inferenceToken).toBe(1);
    expect(report.phases[1].ipcFailures).toBe(1);
    expect(persisted).toHaveLength(1);
    expect(JSON.stringify(report).length).toBeLessThan(64_000);
  } finally {
    benchmark.disposeUiPerformanceBenchmark();
    if (originalDocument) Object.defineProperty(globalThis, "document", originalDocument);
    else Reflect.deleteProperty(globalThis, "document");
    if (originalWindow) Object.defineProperty(globalThis, "window", originalWindow);
    else Reflect.deleteProperty(globalThis, "window");
  }
});

test("cannot finish when not recording", async () => {
  expect(await benchmark.finishUiPerformanceBenchmark()).toBeNull();
});
