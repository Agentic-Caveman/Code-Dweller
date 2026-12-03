import { describe, expect, it } from "vitest";
import { defaultModelProfile } from "../../ipc/modelControl";
import type { ModelProfile } from "../../ipc/sidecar";
import { residentProfileNeedsReload } from "./residentProfile";
import { disabledSplitModes, effectiveSplitMode } from "../modelControlSettings";

const resident: ModelProfile = {
  ...defaultModelProfile(), gpuLayersMode: "adaptive", parallel: 1,
  ctxSize: 4096, tensorSplit: [0.614, 0.386],
};

describe("resident model reload detection", () => {
  it("defaults the manual fit target to zero", () => {
    expect(defaultModelProfile().fitTarget).toBe(0);
    expect(defaultModelProfile().mmap).toBe(false);
    expect(defaultModelProfile().pipelineParallelism).toBe(false);
  });

  it("detects the reported 4096 to 131072 context edit even on a fresh mount", () => {
    expect(residentProfileNeedsReload(resident, { ...resident, ctxSize: 131072 }, 2)).toBe(true);
    expect(residentProfileNeedsReload(resident, { ...resident }, 2)).toBe(false);
  });

  it("compares reserved context using the actual per-slot launch configuration", () => {
    const loaded = { ...resident, kvMode: "reserved" as const, ctxSize: 32768, contextPerSlot: 8192, parallel: 4 };
    const editor = { ...loaded, ctxSize: 4096 };
    expect(residentProfileNeedsReload(loaded, editor, 2)).toBe(false);
    expect(residentProfileNeedsReload(loaded, { ...editor, contextPerSlot: 16384 }, 2)).toBe(true);
    expect(residentProfileNeedsReload(loaded, { ...editor, parallel: 2 }, 2)).toBe(true);
  });

  it("compares each resident independently when switching models or returning to MCC", () => {
    const other = { ...resident, ctxSize: 32768, parallel: 4 };
    expect(residentProfileNeedsReload(resident, { ...resident, ctxSize: 131072 }, 2)).toBe(true);
    expect(residentProfileNeedsReload(other, other, 2)).toBe(false);
    expect(residentProfileNeedsReload(resident, { ...resident, ctxSize: 131072 }, 2)).toBe(true);
  });

  it("ignores session-only fields, probe metadata and native serialization differences", () => {
    const manual: ModelProfile = { ...resident, gpuLayersMode: "manual" };
    const loaded = { ...manual, tensorSplit: manual.tensorSplit!.map(Math.fround),
      vision: null, mmproj: null, role: "caveman", lastToolProbeAt: "earlier" };
    const edited = { ...manual, role: "subagent", lastToolProbeAt: "later" };
    expect(residentProfileNeedsReload(loaded, edited, 2)).toBe(false);
    expect(residentProfileNeedsReload(resident, { ...resident, tensorSplit: [1, 0], nGpuLayers: 15 }, 2)).toBe(false);
    expect(residentProfileNeedsReload(manual, { ...manual, tensorSplit: [1, 0] }, 2)).toBe(true);
  });

  it("detects the other editable server settings that require reload", () => {
    const edits: Partial<ModelProfile>[] = [
      { parallel: 4 }, { pipelineParallelism: true }, { kvMode: "reserved", contextPerSlot: 4096 },
      { gpuLayersMode: "auto" }, { adaptiveRamOffload: true },
      { cacheTypeK: "q8_0" }, { cacheTypeV: "q8_0" }, { batchSize: 512 },
      { ubatchSize: 128 }, { fit: false }, { flashAttention: false },
      { cacheRam: 0 }, { cachePrompt: false }, { cacheReuse: 32 },
      { vision: false }, { mmproj: "projector.gguf" }, { specType: "draft-mtp" },
      { threads: 8 }, { seed: 42 }, { mmap: true }, { mlock: true },
      { warmup: true }, { perf: true }, { nCpuMoe: 2 }, { moeCacheMib: 512 },
    ];
    for (const patch of edits) {
      expect(residentProfileNeedsReload(resident, { ...resident, ...patch }, 2), JSON.stringify(patch)).toBe(true);
    }
  });

  it("locks adaptive to Layer, preserving manual split settings for other modes", () => {
    for (const splitMode of ["none", "row", "tensor", "layer"] as const) {
      const saved = { ...resident, splitMode, mainGpu: 1 };
      expect(effectiveSplitMode(saved)).toBe("layer");
      expect(disabledSplitModes(saved)).toEqual(["row", "tensor", "none"]);
      expect(residentProfileNeedsReload(resident, saved, 2)).toBe(false);
      expect(saved.splitMode).toBe(splitMode);
      const manual = { ...saved, gpuLayersMode: "manual" as const };
      expect(effectiveSplitMode(manual)).toBe(splitMode);
      expect(disabledSplitModes(manual)).toEqual([]);
    }
  });

  it("ignores stale RAM policy without explicit consent", () => {
    expect(residentProfileNeedsReload(resident, { ...resident, adaptiveRamOffload: false, adaptiveRamMode: "aggressive" }, 2)).toBe(false);
    expect(residentProfileNeedsReload(resident, { ...resident, adaptiveRamOffload: true, adaptiveRamMode: "aggressive" }, 2)).toBe(true);
  });

  it("never claims Loaded when the resident profile is unavailable", () => {
    expect(residentProfileNeedsReload(null, resident, 2)).toBe(true);
    expect(residentProfileNeedsReload(undefined, resident, 2)).toBe(true);
  });

  it("ignores historical adaptive fit targets but reloads when a manual fit target changes", () => {
    const legacy = { ...resident, fitTarget: 2048 };
    expect(residentProfileNeedsReload(resident, legacy, 2)).toBe(false);
    const manual = { ...resident, gpuLayersMode: "manual" as const };
    expect(residentProfileNeedsReload(manual, { ...manual, fitTarget: 2048 }, 2)).toBe(true);
  });
});
