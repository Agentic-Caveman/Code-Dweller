import { describe, expect, it } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { PersistedTrialJournal, PlacementMeasurements, RuntimePlacementDetails } from "./OptimizationPanel";
import type { PlacementEvidence } from "../../ipc/placementOptimization";

const evidence: PlacementEvidence = {
  attempt: { id: "attempt-fixture", modelId: "local:fixture", status: "cache_reused", context: 8192,
    workload: [4096, 128], baseline: [15, 10], selected: [25, 0], selectedPipeline: false,
    selectionSource: "measured", fitSeconds: 1.2, ready: true, updatedAt: 1 },
  calibration: { prompt_tokens: 4096, generated_tokens: 128, expanded: true, calibration_seconds: 34,
    rows: [
      { context: 8192, pipeline_parallelism: false, qualified: false, conditions: { shape: [256, 64] }, split: [15, 10], prefill_tps: 100, decode_tps: 20, samples: 3 },
      { context: 8192, pipeline_parallelism: false, qualified: true, conditions: { shape: [256, 64] }, split: [25, 0], prefill_tps: 125, decode_tps: 18, samples: 3 },
    ] },
  history: null, estimatedWorkload: null, recalibrationRequested: false,
};

describe("Optimization placement evidence", () => {
  it("reports observed split, pipeline, mmap, model buffers, and RAM residency", () => {
    const html = renderToStaticMarkup(<RuntimePlacementDetails report={{
      layerSplit: { total: 25, devices: { CPU: 0, CUDA0: 11, CUDA1: 14 } },
      layerSplitNotApplicable: false, pipelineParallelism: false, effectiveMmap: false,
      modelBuffersMib: { CUDA1: 4000, CUDA0: 6000 }, partialRamOffload: false,
    }} />);
    expect(html).toContain("11:14");
    expect(html).toContain("CUDA0: 11, CUDA1: 14");
    expect(html).toContain("Actual pipeline parallelism: Disabled");
    expect(html).toContain("Effective mmap: Disabled");
    expect(html).toContain("Partial RAM offload: Disabled");
    expect(html).toContain("Model buffers: CUDA0: 6,000 MiB, CUDA1: 4,000 MiB");
    expect(html).not.toContain("25:0");
  });

  it("leaves unavailable runtime state unknown instead of inferring from CPU layer count", () => {
    const html = renderToStaticMarkup(<RuntimePlacementDetails />);
    expect(html).toContain("Actual pipeline parallelism: Not reported by runtime");
    expect(html).toContain("Effective mmap: Not reported by runtime");
    expect(html).toContain("Partial RAM offload: Not reported by runtime");
    expect(html).toContain("Model buffers: Not reported by runtime");
    const row = renderToStaticMarkup(<RuntimePlacementDetails report={{
      layerSplit: { total: 25, devices: { CPU: 0, CUDA0: 25 } },
      layerSplitNotApplicable: false, pipelineParallelism: false, partialRamOffload: null,
    }} />);
    expect(row).toContain("CPU-assigned layers: 0");
    expect(row).toContain("Actual pipeline parallelism: Disabled");
    expect(row).toContain("Partial RAM offload: Not reported by runtime");
  });

  it("shows the persisted journal whenever a receipt is available", () => {
    const path = "C:\\Users\\TestUser\\AppData\\Local\\CodeDweller\\placement-trials.jsonl";
    const html = renderToStaticMarkup(<PersistedTrialJournal path={path} />);
    expect(html).toContain("Persisted trial journal");
    expect(html).toContain("select-text");
    expect(html).toContain(path);
    expect(renderToStaticMarkup(<PersistedTrialJournal path={null} />)).toBe("");
  });
  it("reports measured gains and regressions relative to stock, not hypothetical rates", () => {
    const html = renderToStaticMarkup(<PlacementMeasurements evidence={evidence} />);
    expect(html).toContain("125.00");
    expect(html).toContain("256 prompt / 64 generated tokens per sample");
    expect(html).toContain("ranking workload 4,096 / 128");
    expect(html).toContain("+25.0%");
    expect(html).toContain("-10.0%");
    expect(html).toContain("Selected by fitter");
    expect(html).toContain("not guaranteed live speedups");
  });

  it("does not present a graph fallback as a measured selection", () => {
    const html = renderToStaticMarkup(<PlacementMeasurements evidence={{
      ...evidence, attempt: { ...evidence.attempt!, selectionSource: "graph_heuristic" },
    }} />);
    expect(html).not.toContain("Selected by fitter");
  });

  it("distinguishes alternate loading modes at the same measured split", () => {
    const html = renderToStaticMarkup(<PlacementMeasurements evidence={{
      ...evidence,
      attempt: { ...evidence.attempt!, selectionSource: "measured_ram", selected: [14, 8], selectedLoadMode: "none" },
      calibration: { ...evidence.calibration!, rows: [
        { split: [14, 8], prefill_tps: 500, decode_tps: 40, samples: 1 },
        { context: 8192, pipeline_parallelism: false, qualified: true, split: [14, 8], prefill_tps: 900, decode_tps: 45, samples: 1, load_mode: "none", host_required_bytes: 8 * 1024 ** 3 },
      ] },
    }} />);
    expect(html).toContain("mmap off");
    expect(html.match(/Selected by fitter/g)).toHaveLength(1);
  });

  it("does not invent evidence before calibration", () => {
    const html = renderToStaticMarkup(<PlacementMeasurements evidence={{
      ...evidence, calibration: null,
    }} />);
    expect(html).toContain("No compatible calibration measurements");
    expect(html).not.toContain("125.00");
  });
});
