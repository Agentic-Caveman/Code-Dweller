#!/usr/bin/env bun
/**
 * Controlled replay of the former per-listener Tauri bridge and the new
 * shared bridge under identical execution-event fan-out. This is a JavaScript
 * microbenchmark, NOT a replacement for live WebView frame/IPC measurements.
 *
 * Run: bun scripts/bench-execution-event-fanout.mjs
 */
import { performance } from "node:perf_hooks";

const SUBSCRIBERS = 13;
const EVENTS = 20_000;
const ITERATIONS = 11;

function exercise(shared) {
  const events = Array.from({ length: EVENTS }, (_, i) => ({
    type: i % 20 === 0 ? "toolExecuted" : "executionProgress",
    seq: i,
    requestId: "agent-" + (i % 4),
    payload: { toolName: "run_command", status: i % 3 },
  }));
  const delivered = { count: 0 };
  const consumers = Array.from({ length: SUBSCRIBERS }, () => () => { delivered.count += 1; });
  const normalize = (event) => ({ ...event, lifecycleStatus: event.payload.status });
  const start = performance.now();
  let bridgeCallbacks = 0;
  let normalizations = 0;
  for (const event of events) {
    if (shared) {
      bridgeCallbacks++;
      normalizations++;
      const normalized = normalize(event);
      for (const fn of consumers) fn(normalized);
    } else {
      for (const fn of consumers) {
        bridgeCallbacks++;
        normalizations++;
        fn(normalize(event));
      }
    }
  }
  return {
    elapsedMs: performance.now() - start,
    bridgeCallbacks,
    normalizations,
    delivered: delivered.count,
  };
}

function benchmark(shared) {
  const runs = Array.from({ length: ITERATIONS }, () => exercise(shared));
  const ms = runs.map((run) => run.elapsedMs).sort((a, b) => a - b);
  const { bridgeCallbacks, normalizations, delivered } = runs[0];
  return {
    medianMs: Number(ms[Math.floor(ms.length / 2)].toFixed(3)),
    minMs: Number(ms[0].toFixed(3)),
    maxMs: Number(ms.at(-1).toFixed(3)),
    bridgeCallbacks,
    normalizations,
    delivered,
  };
}

exercise(false);
exercise(true);
const before = benchmark(false);
const after = benchmark(true);
if (before.delivered !== after.delivered || after.bridgeCallbacks !== EVENTS) {
  throw new Error("benchmark attribution mismatch");
}
const report = {
  kind: "synthetic_execution_event_replay",
  caveat: "Does not measure WebView UI stalls, native IPC latency, or actual agent tools",
  events: EVENTS,
  consumers: SUBSCRIBERS,
  before,
  after,
  avoidedNativeCallbacks: before.bridgeCallbacks - after.bridgeCallbacks,
  avoidedNormalizations: before.normalizations - after.normalizations,
  medianCpuTimeRatio: Number((before.medianMs / after.medianMs).toFixed(2)),
};
console.log(JSON.stringify(report, null, 2));
