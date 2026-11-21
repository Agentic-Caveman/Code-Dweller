import { invoke as tauriInvoke } from "@tauri-apps/api/core";
import {
  benchmarkActivity, benchmarkEventLoopDelay, benchmarkFrame,
  benchmarkInvoke, benchmarkIpcPing, benchmarkLongTask, benchmarkSubscribers,
} from "./uiPerformanceBenchmark";

const SCHEMA_VERSION = 1;
const EVENT_LOOP_INTERVAL_MS = 100;
const UI_STALL_THRESHOLD_MS = 250;
const IPC_PING_INTERVAL_MS = 2000;
const IPC_DELAY_THRESHOLD_MS = 500;
const CAPTURE_COOLDOWN_MS = 15000;
const RECENT_SAMPLE_LIMIT = 24;
const STREAM_BUCKET_MS = 1000;
const STREAM_BUCKET_LIMIT = 12;

type LagTriggerKind = "eventLoopStall" | "frameGap" | "longTask" | "ipcPingDelay";
type InvokeOutcome = "ok" | "error";
type StreamActivityKind = "notify" | "reasoningEmit" | "visualFlush";
type EventActivityKind = "inferenceToken" | "inferenceTimings" | "tokenCount" | "executionEvent";

interface DurationSample {
  atUnixMs: number;
  durationMs: number;
}

interface InvokeState {
  command: string;
  startedAt: number;
  startedUnixMs: number;
}

interface InvokeSample {
  command: string;
  durationMs: number;
  outcome: InvokeOutcome;
  completedAtUnixMs: number;
}

interface PingSample {
  startedAtUnixMs: number;
  backendReceivedAtMs: number;
  resolvedAtUnixMs: number;
  dispatchDelayMs: number;
  returnDelayMs: number;
  roundTripMs: number;
}

interface ActivityBucket {
  startedAtUnixMs: number;
  notify: number;
  reasoningEmit: number;
  visualFlush: number;
  inferenceToken: number;
  inferenceTimings: number;
  tokenCount: number;
  executionEvent: number;
  maxActiveStreams: number;
}

interface UiLagPing {
  backendReceivedAtMs: number;
}

interface JsHeapSnapshot {
  usedBytes: number;
  totalBytes: number;
  limitBytes: number;
}

let installed = false;
let nextInvokeId = 0;
let lastCaptureAt = Number.NEGATIVE_INFINITY;
let lastEventLoopTickAt = 0;
let lastFrameAt = 0;
let pingInFlightStartedAt: number | null = null;
let pingTimer: number | null = null;
const probeDisposers: Array<() => void> = [];
let activeExecutionSubscribers = 0;
let probeGeneration = 0;

const activeInvokes = new Map<number, InvokeState>();
const activeStreams = new Set<string>();
const recentInvokes: InvokeSample[] = [];
const recentPings: PingSample[] = [];
const recentLongTasks: DurationSample[] = [];
const recentEventLoopStalls: DurationSample[] = [];
const recentFrameGaps: DurationSample[] = [];
const activityBuckets: ActivityBucket[] = [];

function now(): number {
  return performance.now();
}

function unixNow(): number {
  return Date.now();
}

function pushBounded<T>(items: T[], value: T): void {
  items.push(value);
  if (items.length > RECENT_SAMPLE_LIMIT) items.splice(0, items.length - RECENT_SAMPLE_LIMIT);
}

function rounded(value: number): number {
  return Math.max(0, Math.round(value));
}

function currentActivityBucket(): ActivityBucket {
  const at = unixNow();
  const startedAtUnixMs = Math.floor(at / STREAM_BUCKET_MS) * STREAM_BUCKET_MS;
  const current = activityBuckets[activityBuckets.length - 1];
  if (current?.startedAtUnixMs === startedAtUnixMs) return current;

  const bucket: ActivityBucket = {
    startedAtUnixMs,
    notify: 0,
    reasoningEmit: 0,
    visualFlush: 0,
    inferenceToken: 0,
    inferenceTimings: 0,
    tokenCount: 0,
    executionEvent: 0,
    maxActiveStreams: activeStreams.size,
  };
  activityBuckets.push(bucket);
  if (activityBuckets.length > STREAM_BUCKET_LIMIT) {
    activityBuckets.splice(0, activityBuckets.length - STREAM_BUCKET_LIMIT);
  }
  return bucket;
}

function jsHeapSnapshot(): JsHeapSnapshot | null {
  const memory = (
    performance as Performance & {
      memory?: {
        usedJSHeapSize: number;
        totalJSHeapSize: number;
        jsHeapSizeLimit: number;
      };
    }
  ).memory;
  if (!memory) return null;
  return {
    usedBytes: memory.usedJSHeapSize,
    totalBytes: memory.totalJSHeapSize,
    limitBytes: memory.jsHeapSizeLimit,
  };
}

function activeInvokeSnapshot() {
  const at = now();
  return Array.from(activeInvokes.values()).map((entry) => ({
    command: entry.command,
    durationMs: rounded(at - entry.startedAt),
    startedAtUnixMs: entry.startedUnixMs,
  }));
}

function recentCopy<T>(items: T[]): T[] {
  return items.slice(-RECENT_SAMPLE_LIMIT);
}

async function persistCapture(kind: LagTriggerKind, durationMs: number): Promise<void> {
  const at = now();
  if (at - lastCaptureAt < CAPTURE_COOLDOWN_MS) return;
  lastCaptureAt = at;

  const sample = {
    schemaVersion: SCHEMA_VERSION,
    capturedAt: new Date().toISOString(),
    trigger: {
      kind,
      durationMs: rounded(durationMs),
    },
    page: {
      visibility: document.visibilityState,
      focused: document.hasFocus(),
    },
    activeInvokeCount: activeInvokes.size,
    activeInvokes: activeInvokeSnapshot(),
    recentInvokes: recentCopy(recentInvokes),
    recentIpcPings: recentCopy(recentPings),
    activePingAgeMs:
      pingInFlightStartedAt === null ? null : rounded(now() - pingInFlightStartedAt),
    activeStreamCount: activeStreams.size,
    activeExecutionSubscribers,
    activityBySecond: activityBuckets.slice(),
    recentLongTasks: recentCopy(recentLongTasks),
    recentEventLoopStalls: recentCopy(recentEventLoopStalls),
    recentFrameGaps: recentCopy(recentFrameGaps),
    jsHeap: jsHeapSnapshot(),
  };

  try {
    await tauriInvoke("ui_lag_diagnostics_record", { sample });
    // Captures are persisted to the diagnostic log. Logging each sample as a
    // warning forces DevTools to retain/render huge numbers of expandable
    // objects and can itself degrade the UI under load.
  } catch (error) {
    console.warn("[ui-lag-diag] capture write failed", error);
  }
}

function noteDuration(
  target: DurationSample[],
  kind: LagTriggerKind,
  durationMs: number,
  captureThresholdMs: number,
): void {
  const sample = { atUnixMs: unixNow(), durationMs: rounded(durationMs) };
  pushBounded(target, sample);
  if (durationMs >= captureThresholdMs) void persistCapture(kind, durationMs);
}

function installEventLoopProbe(): void {
  lastEventLoopTickAt = now();
  const timer = window.setInterval(() => {
    const at = now();
    const elapsedMs = at - lastEventLoopTickAt;
    lastEventLoopTickAt = at;
    if (document.visibilityState !== "visible") return;
    const stallMs = elapsedMs - EVENT_LOOP_INTERVAL_MS;
    benchmarkEventLoopDelay(Math.max(0, stallMs));
    if (stallMs >= 50) {
      noteDuration(recentEventLoopStalls, "eventLoopStall", stallMs, UI_STALL_THRESHOLD_MS);
    }
  }, EVENT_LOOP_INTERVAL_MS);
  probeDisposers.push(() => window.clearInterval(timer));
}

function installFrameProbe(): void {
  lastFrameAt = now();
  let frameId = 0;
  const frame = (at: number) => {
    benchmarkFrame(at);
    const gapMs = at - lastFrameAt;
    lastFrameAt = at;
    if (document.visibilityState === "visible" && gapMs >= 50) {
      noteDuration(recentFrameGaps, "frameGap", gapMs, UI_STALL_THRESHOLD_MS);
    }
    frameId = window.requestAnimationFrame(frame);
  };
  frameId = window.requestAnimationFrame(frame);
  probeDisposers.push(() => window.cancelAnimationFrame(frameId));
}

function installLongTaskProbe(): void {
  if (typeof PerformanceObserver === "undefined") return;
  try {
    const observer = new PerformanceObserver((list) => {
      for (const entry of list.getEntries()) {
        if (entry.duration < 50) continue;
        benchmarkLongTask(entry.duration);
        noteDuration(recentLongTasks, "longTask", entry.duration, UI_STALL_THRESHOLD_MS);
      }
    });
    observer.observe({ entryTypes: ["longtask"] });
    probeDisposers.push(() => observer.disconnect());
  } catch {
    // Older WebView2 builds can omit Long Tasks. The event-loop and frame probes still work.
  }
}

async function pingBackend(): Promise<void> {
  if (pingInFlightStartedAt !== null || document.visibilityState !== "visible") return;
  const generation = probeGeneration;
  const startedAt = now();
  const startedAtUnixMs = unixNow();
  pingInFlightStartedAt = startedAt;
  try {
    const ping = await tauriInvoke<UiLagPing>("ui_lag_diagnostics_ping");
    // The invoke callback may settle after a hot reload or pagehide. Do not
    // resurrect old measurements in the next recorder generation.
    if (!installed || generation !== probeGeneration) return;
    const resolvedAt = now();
    const resolvedAtUnixMs = unixNow();
    const sample: PingSample = {
      startedAtUnixMs,
      backendReceivedAtMs: ping.backendReceivedAtMs,
      resolvedAtUnixMs,
      dispatchDelayMs: rounded(ping.backendReceivedAtMs - startedAtUnixMs),
      returnDelayMs: rounded(resolvedAtUnixMs - ping.backendReceivedAtMs),
      roundTripMs: rounded(resolvedAt - startedAt),
    };
    benchmarkIpcPing(sample.roundTripMs, sample.dispatchDelayMs, sample.returnDelayMs);
    pushBounded(recentPings, sample);
    if (sample.roundTripMs >= IPC_DELAY_THRESHOLD_MS) {
      void persistCapture("ipcPingDelay", sample.roundTripMs);
    }
  } catch {
    // The lag recorder must never affect app behavior. A failed ping is only supporting evidence.
  } finally {
    if (generation === probeGeneration) pingInFlightStartedAt = null;
  }
}

function installIpcPingProbe(): void {
  void pingBackend();
  pingTimer = window.setInterval(() => void pingBackend(), IPC_PING_INTERVAL_MS);
  probeDisposers.push(() => {
    if (pingTimer !== null) window.clearInterval(pingTimer);
    pingTimer = null;
  });
}

export function installUiLagFlightRecorder(): void {
  if (installed || typeof window === "undefined" || typeof document === "undefined") return;
  installed = true;
  probeGeneration++;
  installEventLoopProbe();
  installFrameProbe();
  installLongTaskProbe();
  installIpcPingProbe();
  window.addEventListener("pagehide", disposeUiLagFlightRecorder);
  probeDisposers.push(() => window.removeEventListener("pagehide", disposeUiLagFlightRecorder));
}

export function disposeUiLagFlightRecorder(): void {
  if (!installed) return;
  installed = false;
  probeGeneration++;
  for (const dispose of probeDisposers.splice(0)) dispose();
  pingInFlightStartedAt = null;
  activeInvokes.clear();
  activeStreams.clear();
  activeExecutionSubscribers = 0;
}

if (import.meta.hot) {
  import.meta.hot.dispose(disposeUiLagFlightRecorder);
}

export function recordUiLagInvokeStart(command: string): number {
  if (!installed) return 0;
  const id = ++nextInvokeId;
  activeInvokes.set(id, {
    command,
    startedAt: now(),
    startedUnixMs: unixNow(),
  });
  return id;
}

export function recordUiLagInvokeEnd(id: number, outcome: InvokeOutcome): void {
  if (!installed || id === 0) return;
  const active = activeInvokes.get(id);
  if (!active) return;
  activeInvokes.delete(id);
  benchmarkInvoke(now() - active.startedAt, outcome === "ok");
  pushBounded(recentInvokes, {
    command: active.command,
    durationMs: rounded(now() - active.startedAt),
    outcome,
    completedAtUnixMs: unixNow(),
  });
}

export function recordUiStreamStarted(messageId: string): void {
  if (!installed) return;
  activeStreams.add(messageId);
  const bucket = currentActivityBucket();
  bucket.maxActiveStreams = Math.max(bucket.maxActiveStreams, activeStreams.size);
}

export function recordUiStreamStopped(messageId: string): void {
  if (!installed) return;
  activeStreams.delete(messageId);
}

export function clearUiStreamActivity(): void {
  if (!installed) return;
  activeStreams.clear();
}

export function recordUiStreamActivity(kind: StreamActivityKind): void {
  if (!installed) return;
  const bucket = currentActivityBucket();
  bucket[kind] += 1;
  benchmarkActivity(kind, activeStreams.size);
  bucket.maxActiveStreams = Math.max(bucket.maxActiveStreams, activeStreams.size);
}

export function recordUiEventActivity(kind: EventActivityKind): void {
  if (!installed) return;
  const bucket = currentActivityBucket();
  bucket[kind] += 1;
  benchmarkActivity(kind, activeStreams.size);
  bucket.maxActiveStreams = Math.max(bucket.maxActiveStreams, activeStreams.size);
}

export function recordUiExecutionSubscribers(count: number): void {
  if (!installed) return;
  activeExecutionSubscribers = count;
  benchmarkSubscribers(count);
}

export function uiLagFlightRecorderStateForTests() {
  return {
    installed,
    activeInvokeCount: activeInvokes.size,
    activeStreamCount: activeStreams.size,
    recentInvokeCount: recentInvokes.length,
    activityBuckets: activityBuckets.map((bucket) => ({ ...bucket })),
    pingTimer,
  };
}
