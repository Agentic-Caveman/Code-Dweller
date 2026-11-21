#!/usr/bin/env bun
/**
 * Analyze real UI flight-recorder JSONL. To compare equivalent workloads,
 * capture before and after with the same number of active model streams,
 * agent/tool workload and measurement duration:
 *
 * bun scripts/compare-ui-lag-captures.mjs BEFORE.jsonl AFTER.jsonl
 *
 * Single-input mode prints a baseline only; it never invents after results.
 */
import fs from "node:fs";

const paths = process.argv.slice(2);
if (paths.length < 1 || paths.length > 2) {
  console.error("usage: bun scripts/compare-ui-lag-captures.mjs BEFORE.jsonl [AFTER.jsonl]");
  process.exit(2);
}

const percentile = (values, percent) => {
  if (values.length === 0) return null;
  const ordered = [...values].sort((a, b) => a - b);
  return Math.round(ordered[Math.floor((ordered.length - 1) * percent)] * 100) / 100;
};

function summary(file) {
  const captures = fs.readFileSync(file, "utf8")
    .split(/\r?\n/).filter(Boolean).map((line, i) => {
      try { return JSON.parse(line); }
      catch { throw new Error("invalid JSONL row " + (i + 1) + " in " + file); }
    });
  const types = {};
  const activity = new Map();
  const pings = new Map();
  const frames = new Map();
  const stalls = new Map();
  const invocations = new Map();
  const times = captures
    .map((capture) => Date.parse(capture.backendRecordedAt ?? capture.sample?.capturedAt))
    .filter(Number.isFinite).sort((a, b) => a - b);
  for (const capture of captures) {
    const sample = capture.sample ?? {};
    const kind = sample.trigger?.kind ?? "unknown";
    types[kind] = (types[kind] ?? 0) + 1;
    for (const a of sample.activityBySecond ?? []) {
      const previous = activity.get(a.startedAtUnixMs);
      if (!previous || a.executionEvent > previous.executionEvent) activity.set(a.startedAtUnixMs, a);
    }
    for (const ping of sample.recentIpcPings ?? []) {
      pings.set(ping.startedAtUnixMs, ping.roundTripMs);
    }
    for (const frame of sample.recentFrameGaps ?? []) {
      frames.set(frame.atUnixMs, frame.durationMs);
    }
    for (const stall of sample.recentEventLoopStalls ?? []) {
      stalls.set(stall.atUnixMs, stall.durationMs);
    }
    for (const call of sample.recentInvokes ?? []) {
      invocations.set(call.completedAtUnixMs + ":" + call.command, call.durationMs);
    }
  }
  const hours = times.length > 1 ? (times.at(-1) - times[0]) / 3_600_000 : 0;
  return {
    file, captures: captures.length,
    first: times.length ? new Date(times[0]).toISOString() : null,
    last: times.length ? new Date(times.at(-1)).toISOString() : null,
    observationHours: Number(hours.toFixed(2)),
    capturesPerHour: hours > 0 ? Number((captures.length / hours).toFixed(1)) : null,
    triggerCounts: types,
    distinctIpcPings: pings.size,
    ipcRoundTripP50Ms: percentile([...pings.values()], 0.5),
    ipcRoundTripP95Ms: percentile([...pings.values()], 0.95),
    distinctFrameGaps: frames.size,
    frameGapP95Ms: percentile([...frames.values()], 0.95),
    distinctEventLoopStalls: stalls.size,
    eventLoopStallP95Ms: percentile([...stalls.values()], 0.95),
    distinctCompletedInvokes: invocations.size,
    invokeP95Ms: percentile([...invocations.values()], 0.95),
    distinctExecutionSeconds: activity.size,
    listenerCallbacksP95PerSecond: percentile(
      [...activity.values()].map((a) => a.executionEvent || 0), 0.95,
    ),
    maxConcurrentStreams: Math.max(0, ...[...activity.values()].map((a) => a.maxActiveStreams || 0)),
  };
}

const before = summary(paths[0]);
const after = paths[1] ? summary(paths[1]) : null;
console.log(JSON.stringify({
  source: "real_app_flight_recorder",
  important: "activityBySecond.executionEvent counted listener callbacks in the old build; shared bridge records distinct received events",
  comparableWorkload: "Must be independently verified: equal streams, tool load, duration and route",
  before,
  after,
}, null, 2));
