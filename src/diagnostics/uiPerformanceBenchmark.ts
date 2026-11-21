import { invoke } from "@tauri-apps/api/core";

/**
 * Development-only, low-overhead A/B benchmark. The SAME file and probe hooks
 * run on both pre-fix experimental and post-fix dev. No prompts, paths, tool
 * contents, credentials or model responses are recorded.
 */
type Phase = "idle" | "work";
type Metric = "ipcRoundTrips" | "ipcDispatch" | "ipcReturn" | "invokeDurations"
  | "eventLoopDelays" | "frameGaps" | "longTasks";
type Activity = "notify" | "reasoningEmit" | "visualFlush" | "inferenceToken"
  | "inferenceTimings" | "tokenCount" | "executionEvent";
type Counts = Record<Activity, number>;
type Series = { count: number; values: number[]; max: number; over250: number; total: number };
type PhaseData = {
  phase: Phase; fromUnixMs: number; untilUnixMs: number | null;
  metrics: Record<Metric, Series>;
  activity: Counts;
  visibleFrameCount: number;
  droppedFrameCount: number;
  activeStreamPeak: number;
  activeSubscribersPeak: number | null;
  ipcFailures: number;
};
type Run = {
  id: string; label: string; startedAt: string; phase: PhaseData;
  phases: PhaseData[]; lastFrameAt: number | null;
  errors: string[];
};

const METRICS: Metric[] = [
  "ipcRoundTrips", "ipcDispatch", "ipcReturn", "invokeDurations",
  "eventLoopDelays", "frameGaps", "longTasks",
];
const ACTIVITIES: Activity[] = [
  "notify", "reasoningEmit", "visualFlush", "inferenceToken",
  "inferenceTimings", "tokenCount", "executionEvent",
];
const MAX_DURATION_SAMPLES = 4000;
let run: Run | null = null;
let control: HTMLDivElement | null = null;
let labelSelect: HTMLSelectElement | null = null;
let phaseText: HTMLSpanElement | null = null;
let statusText: HTMLSpanElement | null = null;
let phaseClock: number | null = null;
let subscriberGauge: (() => number) | null = null;
let sequence = 0;

function freshPhase(phase: Phase): PhaseData {
  return {
    phase, fromUnixMs: Date.now(), untilUnixMs: null,
    metrics: Object.fromEntries(METRICS.map((key) => [key, {
      count: 0, values: [], max: 0, over250: 0, total: 0,
    }])) as unknown as Record<Metric, Series>,
    activity: Object.fromEntries(ACTIVITIES.map((key) => [key, 0])) as Counts,
    visibleFrameCount: 0, droppedFrameCount: 0,
    activeStreamPeak: 0, activeSubscribersPeak: null, ipcFailures: 0,
  };
}

function recordMetric(metric: Metric, value: number): void {
  if (!run || !Number.isFinite(value) || value < 0 || document.visibilityState !== "visible") return;
  const series = run.phase.metrics[metric];
  series.count += 1;
  series.max = Math.max(series.max, value);
  series.total += value;
  if (value >= 250) series.over250 += 1;
  // Uniformly thin large duration series instead of holding unbounded arrays.
  if (series.values.length < MAX_DURATION_SAMPLES) series.values.push(value);
  else if (series.count % Math.ceil(series.count / MAX_DURATION_SAMPLES) === 0) {
    series.values[series.count % MAX_DURATION_SAMPLES] = value;
  }
}

export function benchmarkIpcPing(roundTripMs: number, dispatchMs: number, returnMs: number): void {
  recordMetric("ipcRoundTrips", roundTripMs);
  recordMetric("ipcDispatch", dispatchMs);
  recordMetric("ipcReturn", returnMs);
}
export function benchmarkInvoke(durationMs: number, ok: boolean): void {
  recordMetric("invokeDurations", durationMs);
  if (run && !ok) run.phase.ipcFailures += 1;
}
export function benchmarkEventLoopDelay(delayMs: number): void {
  recordMetric("eventLoopDelays", delayMs);
}
export function benchmarkLongTask(durationMs: number): void {
  recordMetric("longTasks", durationMs);
}
export function benchmarkFrame(at: number): void {
  if (!run) return;
  const previous = run.lastFrameAt;
  run.lastFrameAt = at;
  if (document.visibilityState !== "visible") {
    run.lastFrameAt = null;
    return;
  }
  run.phase.visibleFrameCount += 1;
  if (previous !== null) {
    const gap = at - previous;
    if (gap >= 34) run.phase.droppedFrameCount += 1;
    if (gap >= 50) recordMetric("frameGaps", gap);
  }
}
export function benchmarkActivity(kind: Activity, activeStreams: number): void {
  if (!run) return;
  run.phase.activity[kind] += 1;
  run.phase.activeStreamPeak = Math.max(run.phase.activeStreamPeak, activeStreams);
}
export function benchmarkSubscribers(count: number): void {
  if (!run) return;
  run.phase.activeSubscribersPeak = Math.max(run.phase.activeSubscribersPeak ?? 0, count);
}

function summary(series: Series) {
  const sorted = [...series.values].sort((a, b) => a - b);
  const at = (percent: number) => sorted.length
    ? Math.round(sorted[Math.min(sorted.length - 1, Math.ceil(percent * sorted.length) - 1)] * 10) / 10
    : null;
  return {
    samples: series.count, sampledValues: series.values.length,
    min: sorted.length ? Math.round(sorted[0] * 10) / 10 : null,
    medianMs: at(0.5), p95Ms: at(0.95), p99Ms: at(0.99),
    maxMs: Math.round(series.max * 10) / 10, over250Ms: series.over250,
    averageMs: series.count ? Math.round(series.total / series.count * 10) / 10 : null,
  };
}
function phaseSummary(phase: PhaseData, until: number) {
  const durationMs = Math.max(0, until - phase.fromUnixMs);
  return {
    phase: phase.phase, durationMs, durationSeconds: Math.round(durationMs / 1000),
    visibleFrames: phase.visibleFrameCount,
    averageFps: durationMs ? Math.round(phase.visibleFrameCount * 1000 / durationMs * 10) / 10 : null,
    frameGapsOver34Ms: phase.droppedFrameCount, activeStreamPeak: phase.activeStreamPeak,
    activeSubscribersPeak: phase.activeSubscribersPeak,
    ipcFailures: phase.ipcFailures,
    eventCounts: phase.activity,
    eventRatesPerSecond: Object.fromEntries(ACTIVITIES.map((k) =>
      [k, durationMs ? +(phase.activity[k] * 1000 / durationMs).toFixed(2) : 0])),
    timingsMs: Object.fromEntries(METRICS.map((k) => [k, summary(phase.metrics[k])])),
  };
}

function updateControls(status?: string) {
  if (run && subscriberGauge) benchmarkSubscribers(subscriberGauge());
  if (status && statusText) statusText.textContent = status;
  if (phaseText) phaseText.textContent = run
    ? `${run.label} / ${run.phase.phase.toUpperCase()}: ${Math.round((Date.now() - run.phase.fromUnixMs) / 1000)}s`
    : "Not recording";
}

export function startUiPerformanceBenchmark(label: string): boolean {
  if (run) return false;
  const normalized = label === "before-experimental" ? label : "after-dev";
  const phase = freshPhase("idle");
  run = {
    id: `benchmark-${Date.now()}-${++sequence}`, label: normalized,
    startedAt: new Date().toISOString(), phase, phases: [phase],
    lastFrameAt: null, errors: [],
  };
  if (subscriberGauge) benchmarkSubscribers(subscriberGauge());
  updateControls("Recording idle...");
  return true;
}
export function advanceUiPerformanceBenchmark(): boolean {
  if (!run || run.phase.phase !== "idle") return false;
  run.phase.untilUnixMs = Date.now();
  run.phase = freshPhase("work");
  run.phases.push(run.phase);
  if (subscriberGauge) benchmarkSubscribers(subscriberGauge());
  run.lastFrameAt = null;
  updateControls("Recording workload...");
  return true;
}
export async function finishUiPerformanceBenchmark(): Promise<unknown | null> {
  if (!run) return null;
  const finished = run;
  run = null; // stop collecting before disk/IPC work
  const stoppedAt = Date.now();
  finished.phase.untilUnixMs = stoppedAt;
  const report = {
    schemaVersion: 1, type: "performanceBenchmark",
    runId: finished.id, label: finished.label,
    startedAt: finished.startedAt, finishedAt: new Date(stoppedAt).toISOString(),
    page: { width: window.innerWidth, height: window.innerHeight, pixelRatio: window.devicePixelRatio },
    method: {
      ipcPingEveryMs: 2000, eventLoopProbeEveryMs: 100,
      frameGapThresholdMs: 34, stallThresholdMs: 250,
      independentRenderingTrace: false, retainedDurationSamplesPerMetric: MAX_DURATION_SAMPLES,
      warning: "Same probes on both builds. Event rate is event processing, not a distinct backend event count. FPS is estimated from visible rAF callbacks; DevTools closed recommended.",
    },
    phases: finished.phases.map((p) => phaseSummary(p, p.untilUnixMs ?? stoppedAt)),
  };
  try {
    await invoke("ui_lag_diagnostics_record", { sample: report });
    updateControls("Saved to ui-lag daily JSONL");
  } catch (error) {
    updateControls("SAVE FAILED — copy report");
    console.error("[benchmark] Could not persist result", error);
  }
  (window as Window & { __lastUiBenchmarkReport?: unknown }).__lastUiBenchmarkReport = report;
  return report;
}

/** One small dev-only overlay; does not subscribe to React stores or record text. */
export function installUiPerformanceBenchmark(
  defaultLabel: "before-experimental" | "after-dev",
  activeSubscriberCount?: () => number,
): void {
  if (!import.meta.env.DEV || typeof document === "undefined" || control) return;
  subscriberGauge = activeSubscriberCount ?? null;
  control = document.createElement("div");
  control.setAttribute("data-ui-performance-benchmark", "");
  Object.assign(control.style, {
    position: "fixed", top: "44px", right: "12px", zIndex: "2147483000",
    display: "flex", gap: "6px", alignItems: "center",
    background: "#181a20", color: "#ededed", border: "1px solid #555", borderRadius: "6px",
    padding: "6px", font: "11px/1.4 system-ui,sans-serif", boxShadow: "0 2px 8px #0006",
  });
  labelSelect = document.createElement("select");
  for (const [value, label] of [["after-dev", "AFTER · Dev"], ["before-experimental", "BEFORE · Experimental"]]) {
    const option = document.createElement("option");
    option.value = value; option.textContent = label; labelSelect.appendChild(option);
  }
  labelSelect.value = defaultLabel;
  labelSelect.setAttribute("aria-label", "Benchmark build label");
  const start = document.createElement("button");
  start.textContent = "Start Idle";
  const work = document.createElement("button");
  work.textContent = "Start Work";
  const stop = document.createElement("button");
  stop.textContent = "Finish";
  const copy = document.createElement("button");
  copy.textContent = "Copy";
  phaseText = document.createElement("span");
  statusText = document.createElement("span");
  statusText.textContent = "";
  for (const item of [labelSelect, start, work, stop, copy]) {
    Object.assign(item.style, { font: "inherit", padding: "3px 5px", cursor: "pointer", color: "#f3f3f3", background: "#333842", border: "1px solid #555", borderRadius: "3px" });
  }
  start.onclick = () => { startUiPerformanceBenchmark(labelSelect!.value); updateControls(); };
  work.onclick = () => { advanceUiPerformanceBenchmark(); updateControls(); };
  stop.onclick = () => { void finishUiPerformanceBenchmark(); };
  copy.onclick = () => {
    const report = (window as Window & { __lastUiBenchmarkReport?: unknown }).__lastUiBenchmarkReport;
    if (report) void navigator.clipboard.writeText(JSON.stringify(report, null, 2)).then(
      () => updateControls("Report copied"),
      () => updateControls("Copy failed — see ui-lag log"),
    );
  };
  control.append(labelSelect, start, work, stop, copy, phaseText, statusText);
  document.body.append(control);
  phaseClock = window.setInterval(() => updateControls(), 1000);
  updateControls();
}

export function disposeUiPerformanceBenchmark(): void {
  if (phaseClock !== null) window.clearInterval(phaseClock);
  phaseClock = null;
  control?.remove(); control = null; labelSelect = null; phaseText = null; statusText = null;
  run = null;
  subscriberGauge = null;
}
if (import.meta.hot) import.meta.hot.dispose(disposeUiPerformanceBenchmark);
