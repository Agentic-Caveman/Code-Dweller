import { describe, expect, it } from "vitest";
import { renderToStaticMarkup } from "react-dom/server";
import { currentPlacementEvidence, isTerminalPlacementStatus, placementLoadLabel, PlacementLoadStatus } from "./PlacementLoadStatus";
import type { PlacementEvidence } from "../../ipc/placementOptimization";

function fixture(status: string, ready = false): PlacementEvidence {
  return {
    attempt: { id: "new-attempt", modelId: "repo/model.gguf", status, context: 4096,
      workload: [2048, 128], baseline: [16, 9], selected: [25, 0],
      selectionSource: "measured", fitSeconds: 0.95, ready, updatedAt: 1 },
    calibration: { prompt_tokens: 2048, generated_tokens: 128, expanded: true,
      rows: [], calibration_seconds: 54.4075186 },
    history: null, estimatedWorkload: null, recalibrationRequested: false,
  };
}

describe("MCC placement load status", () => {
  it("ignores an earlier attempt and evidence from another model", () => {
    const evidence = fixture("calibrated", true);
    expect(currentPlacementEvidence(evidence, "repo/model.gguf", "new-attempt")).toBeNull();
    expect(currentPlacementEvidence(evidence, "other.gguf", null)).toBeNull();
    expect(currentPlacementEvidence(evidence, "repo/model.gguf", "old-attempt")).toBe(evidence);
  });

  it("shows real checking and calibration phases rather than fake percentages", () => {
    expect(placementLoadLabel(fixture("checking"))).toBe("Checking configuration…");
    const evidence = fixture("calibrating");
    expect(placementLoadLabel(evidence)).toBe("Calibrating GPU placement…");
    const html = renderToStaticMarkup(<PlacementLoadStatus loading evidence={evidence} elapsedSeconds={24} />);
    expect(html).toContain("Calibrating GPU placement");
    expect(html).toContain("24 s elapsed");
    expect(html).not.toContain("54.4 s");
    expect(html).not.toContain("%");
  });

  it("distinguishes candidate discovery, allocation validation, loading, and ready", () => {
    expect(placementLoadLabel(fixture("discovering_candidates"))).toBe("Discovering placement candidates…");
    expect(renderToStaticMarkup(<PlacementLoadStatus loading evidence={fixture("validating_allocation")} elapsedSeconds={3} />))
      .toContain("Validating allocation");
    expect(renderToStaticMarkup(<PlacementLoadStatus loading evidence={fixture("loading_model")} elapsedSeconds={4} />))
      .toContain("Loading model");
    expect(renderToStaticMarkup(<PlacementLoadStatus loading={false} evidence={fixture("ready", true)} elapsedSeconds={4} />))
      .toContain("Model ready");
  });

  it("renders actual candidate progress during discovery and both calibration policies", () => {
    for (const status of ["discovering_candidates", "discovering", "calibrating", "calibrating_ram"]) {
      const evidence = fixture(status);
      evidence.attempt!.detail = "Evaluating 65536 tokens, layers [15, 10], mmap none, pipeline Some(false) (7 tried)";
      const html = renderToStaticMarkup(<PlacementLoadStatus loading evidence={evidence} elapsedSeconds={90} />);
      expect(html).toContain(evidence.attempt!.detail);
      expect(html).toContain("90 s elapsed");
      expect(html).not.toContain("%");
    }
  });

  it("distinguishes finished calibration, actual loading, and cached reuse", () => {
    const calibrated = fixture("calibrated");
    expect(renderToStaticMarkup(<PlacementLoadStatus loading evidence={calibrated} elapsedSeconds={57} />))
      .toContain("Calibration saved");
    expect(renderToStaticMarkup(<PlacementLoadStatus loading={false} evidence={fixture("calibrated", true)} elapsedSeconds={57} />))
      .toContain("54.4 s");
    const reused = renderToStaticMarkup(<PlacementLoadStatus loading evidence={fixture("cache_reused")} elapsedSeconds={2} />);
    expect(reused).toContain("Reusing calibration");
    expect(reused).not.toContain("54.4 s");
  });

  it("keeps terminal recovery states visible after loading ends", () => {
    for (const status of ["ready", "failed", "cancelled", "interrupted", "no_feasible_placement",
      "calibration_blocked", "calibration_failed", "live_fit_rejected", "load_failed"]) {
      expect(isTerminalPlacementStatus(status), status).toBe(true);
    }
    expect(isTerminalPlacementStatus("calibrating")).toBe(false);
    expect(placementLoadLabel(fixture("interrupted"))).toBe("Calibration interrupted");
  });

  it("reports unsupported adaptive configuration without launching a standard-fitting fallback", () => {
    const fallback = fixture("unsupported_configuration");
    const html = renderToStaticMarkup(<PlacementLoadStatus loading={false} evidence={fallback} elapsedSeconds={5} />);
    expect(html).toContain("Model not launched");
    expect(html).not.toContain("standard fitting");
    expect(html).toContain("Configuration not supported");
    expect(html).not.toContain("Calibration saved");
    const failed = renderToStaticMarkup(<PlacementLoadStatus loading={false} evidence={fixture("load_failed")} elapsedSeconds={5} />);
    expect(failed).toContain("Model load failed");
    expect(failed).toContain("The runtime did not confirm that the model became ready.");
    expect(renderToStaticMarkup(<PlacementLoadStatus loading evidence={null} elapsedSeconds={5} />)).toContain("Loading model");
  });

  it("reports a blocked calibration without pretending standard fitting is running", () => {
    const blocked = fixture("calibration_blocked");
    blocked.attempt!.detail = "Another calibration holds the calibration lock, or its storage is unavailable.";
    const html = renderToStaticMarkup(<PlacementLoadStatus loading={false} evidence={blocked} elapsedSeconds={10} />);
    expect(html).toContain("Calibration blocked");
    expect(html).toContain("Another calibration holds the calibration lock");
    expect(html).not.toContain("standard fitting");
    expect(renderToStaticMarkup(<PlacementLoadStatus loading={false} evidence={fixture("calibration_failed")} elapsedSeconds={10} />))
      .toContain("Model not launched");
  });

  it("distinguishes measured RAM fallback from a full GPU calibration", () => {
    const running = fixture("calibrating_ram");
    expect(renderToStaticMarkup(<PlacementLoadStatus loading evidence={running} elapsedSeconds={30} />)).toContain("Calibrating partial GPU / RAM placement");
    const partial = fixture("calibrated", true);
    partial.attempt!.selectionSource = "measured_ram";
    partial.attempt!.selected = [14, 9];
    partial.attempt!.detail = "Verified partial GPU / RAM placement: 23/25 layers on GPU, 2 in RAM.";
    const html = renderToStaticMarkup(<PlacementLoadStatus loading={false} evidence={partial} elapsedSeconds={30} />);
    expect(html).toContain("Verified partial GPU / RAM placement");
    expect(html).toContain("23/25 layers on GPU, 2 in RAM");
    expect(html).not.toContain("Calibration saved");

    const reused = fixture("cache_reused", true);
    reused.attempt!.selectionSource = "measured_ram";
    reused.attempt!.detail = partial.attempt!.detail;
    expect(renderToStaticMarkup(<PlacementLoadStatus loading evidence={reused} elapsedSeconds={5} />))
      .toContain("Verified partial GPU / RAM placement");
  });

  it("reports a rejected live admission without claiming a fallback launch", () => {
    const rejected = fixture("live_fit_rejected");
    const html = renderToStaticMarkup(<PlacementLoadStatus loading={false} evidence={rejected} elapsedSeconds={2} />);
    expect(html).toContain("Adaptive placement rejected");
    expect(html).toContain("Model not launched");
    expect(html).not.toContain("standard fitting");
  });
});
