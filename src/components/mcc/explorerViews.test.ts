import { describe, expect, test } from "bun:test";
import {
  companionLabel,
  downloadChoices,
  downloadJobsFor,
  groupRepoFiles,
  fitVerdict,
  formatCompact,
  formatContext,
  formatParams,
  projectorFor,
  quantChoices,
  relativeTime,
  sortResults,
} from "./explorerViews";
import type { ExplorerRepoFile, HuggingFaceExplorerResult } from "../../ipc/modelControl";
import type { ExplorerGgufFile } from "./explorerViews";

const GB = 1_000_000_000;
const VRAM_32GB = 32 * 1024;

function gguf(overrides: Partial<ExplorerGgufFile> & { name: string; sizeBytes: number }): ExplorerGgufFile {
  return {
    path: overrides.name,
    quantization: "Q4_K_M",
    role: "weights",
    parts: [overrides.path ?? overrides.name],
    dynamic: false,
    ...overrides,
  };
}

function result(overrides: Partial<HuggingFaceExplorerResult> = {}): HuggingFaceExplorerResult {
  return {
    id: "repo-gguf",
    name: "Model",
    family: "model",
    provider: "someone",
    hfOrg: "someone",
    hfRepo: "someone/Model-GGUF",
    filename: "",
    description: "",
    quantization: "GGUF",
    sizeBytes: 0,
    requiredVramGb: 18,
    contextWindow: 131072,
    vision: false,
    tools: false,
    reasoning: false,
    fitsDetectedVram: true,
    source: "search",
    quantizations: [],
    downloads: 0,
    likes: 0,
    updatedAt: null,
    ...overrides,
  };
}

function repoFile(path: string, sizeBytes: number): ExplorerRepoFile {
  return { path, name: path.split("/").pop() ?? path, sizeBytes };
}

describe("a repo's files are not a repo's choices", () => {
  test("a projector is not a quantisation", () => {
    // The Explorer listed `BF16 · 1.5 GB` among the quants of a 30B model. It
    // was the vision encoder, which is not a choice you download alone.
    const files = groupRepoFiles([
      repoFile("Model-Q4_K_M.gguf", 22 * GB),
      repoFile("mmproj-BF16.gguf", 1.5 * GB),
      repoFile("mmproj-F32.gguf", 3 * GB),
    ]);
    const weights = files.filter((file) => file.role === "weights");
    expect(weights).toHaveLength(1);
    expect(weights[0].quantization).toBe("Q4_K_M");
    // The projectors are still returned — a vision model needs one — but they
    // are marked for what they are, and they sort after the weights.
    expect(files.filter((file) => file.role === "projector")).toHaveLength(2);
    expect(files[0].role).toBe("weights");
  });

  test("speculative drafters and tokenizer-only GGUFs are not model weight choices", () => {
    const files = groupRepoFiles([
      repoFile("MiMo-V2.6-Flash-RL-Q2_K-00001-of-00002.gguf", 10 * GB),
      repoFile("MiMo-V2.6-Flash-RL-Q2_K-00002-of-00002.gguf", 120 * GB),
      repoFile("mtp-MiMo-V2.6-Flash-RL-Q4_0.gguf", 2 * GB),
      repoFile("dflash-MiMo-V2.6-Flash-RL-Q8_0.gguf", 1 * GB),
      repoFile("imatrix-Qwen3.8-Flash-Next.gguf", 13.6 * 1024 * 1024),
      repoFile("mmproj-MiMo-V2.6-Flash-RL-Q8_0.gguf", 0.5 * GB),
      repoFile("Kimi-K3-tokenizer.gguf", 0.006 * GB),
    ]);
    expect(files.filter((file) => file.role === "weights")).toHaveLength(1);
    expect(files.filter((file) => file.role === "auxiliary")).toHaveLength(4);
    expect(files.filter((file) => file.role === "projector")).toHaveLength(1);
    const choices = quantChoices(files, 300 * 1024);
    expect(choices).toHaveLength(1);
    expect(choices[0].file.parts).toHaveLength(2);
    expect(choices[0].file.sizeBytes).toBe(130 * GB);
  });

  test("full DavidAU Qwen3.6 Fable Fusion MTP quantizations remain downloadable weights", () => {
    const prefix = "Qwen3.6-27B-Fable-Fus-711-UnHeretic-NM-DAU-NEO-MAX-NEO";
    const files = groupRepoFiles([
      repoFile(`${prefix}-MTP-Q4_K_M.gguf`, 17.23 * GB),
      repoFile(`${prefix}-Q4_K_M.gguf`, 16.81 * GB),
      repoFile("mtp-draft-Q8_0.gguf", 1.5 * GB),
    ]);
    expect(files.filter((file) => file.role === "weights")).toHaveLength(2);
    expect(files.filter((file) => file.role === "auxiliary")).toHaveLength(1);
    expect(quantChoices(files, 32 * 1024)).toHaveLength(2);
  });

  test("a split quantisation is one choice the size of all its parts", () => {
    const files = groupRepoFiles([
      repoFile("Q8_0/Model-Q8_0-00002-of-00003.gguf", 30 * GB),
      repoFile("Q8_0/Model-Q8_0-00001-of-00003.gguf", 30 * GB),
      repoFile("Q8_0/Model-Q8_0-00003-of-00003.gguf", 20 * GB),
    ]);
    expect(files).toHaveLength(1);
    expect(files[0].sizeBytes).toBe(80 * GB);
    expect(files[0].parts).toHaveLength(3);
    // Downloading starts at the first shard, and the parts stay in order — a
    // set fetched out of order is a model that will not load.
    expect(files[0].path.endsWith("00001-of-00003.gguf")).toBe(true);
    expect(files[0].parts[2]).toBe("Q8_0/Model-Q8_0-00003-of-00003.gguf");
  });

  test("a dynamic quant is told apart from the stock one beside it", () => {
    const files = groupRepoFiles([
      repoFile("Model-UD-IQ2_M.gguf", 17.2 * GB),
      repoFile("Model-IQ2_M.gguf", 17 * GB),
    ]);
    expect(files).toHaveLength(2);
    expect(files.every((file) => file.quantization === "IQ2_M")).toBe(true);
    expect(files.filter((file) => file.dynamic)).toHaveLength(1);
    // Smallest first: the machine's constraint is the only ordering that means
    // anything across quant families.
    expect(files[0].sizeBytes).toBeLessThanOrEqual(files[1].sizeBytes);
  });

  test("the quant is read from the end of the name, never from the model", () => {
    // `Qwen3.8-27B-MTP-Q4_K_M` starts with a token that looks quantised.
    const files = groupRepoFiles([
      repoFile("Qwen3.8-27B-MTP-Q4_K_M.gguf", 17 * GB),
      repoFile("no-encoding-in-this-name.gguf", 1 * GB),
    ]);
    const byName = Object.fromEntries(files.map((file) => [file.name, file.quantization]));
    expect(byName["Qwen3.8-27B-MTP-Q4_K_M.gguf"]).toBe("Q4_K_M");
    expect(byName["no-encoding-in-this-name.gguf"]).toBe("GGUF");
  });
});

describe("what happens if you download this", () => {
  test("a quant fits when the weights and their working room both fit", () => {
    expect(fitVerdict(22 * GB, VRAM_32GB)).toBe("full");
    // A 32 GiB card holds 34.4 decimal GB, so 34 GB of weights fit and their
    // working room does not.
    expect(fitVerdict(34 * GB, VRAM_32GB)).toBe("partial");
    expect(fitVerdict(200 * GB, VRAM_32GB)).toBe("over");
  });

  test("adaptive estimates can use actual free VRAM without an artificial reserve", () => {
    const gpu = [{ index: 0, name: "GPU", vramTotalMb: 8192, vramUsedMb: 0, vramFreeMb: 8192 }];
    const weights = 7 * 1024 ** 3;
    expect(fitVerdict(weights, gpu)).toBe("partial");
    expect(fitVerdict(weights, gpu, null, 0, 0)).toBe("full");
  });

  test("with no detected GPU nothing is promised", () => {
    expect(fitVerdict(4 * GB, 0)).toBe("partial");
  });

  test("the recommendation is the best quant that still fits, not the smallest", () => {
    const choices = quantChoices(
      [
        gguf({ name: "IQ2_XXS.gguf", sizeBytes: 9 * GB, quantization: "IQ2_XXS" }),
        gguf({ name: "Q4_K_M.gguf", sizeBytes: 22 * GB }),
        gguf({ name: "Q8_0.gguf", sizeBytes: 33 * GB, quantization: "Q8_0" }),
      ],
      VRAM_32GB,
    );
    const recommended = choices.filter((choice) => choice.recommended);
    expect(recommended).toHaveLength(1);
    expect(recommended[0].file.quantization).toBe("Q4_K_M");
    expect(choices.find((choice) => choice.file.quantization === "Q8_0")?.verdict).toBe("partial");
  });

  test("projectors are never offered as a quantisation", () => {
    const files = [
      gguf({ name: "Q4_K_M.gguf", sizeBytes: 22 * GB }),
      gguf({ name: "mmproj-F32.gguf", sizeBytes: 3 * GB, quantization: "F32", role: "projector" }),
      gguf({ name: "mmproj-F16.gguf", sizeBytes: 1.5 * GB, quantization: "F16", role: "projector" }),
    ];
    expect(quantChoices(files, VRAM_32GB).map((choice) => choice.file.name)).toEqual(["Q4_K_M.gguf"]);
    // But one comes along, because the model cannot see without it.
    expect(projectorFor(files)?.quantization).toBe("F16");
  });

  test("a repo with no projector asks for none", () => {
    expect(projectorFor([gguf({ name: "Q4_K_M.gguf", sizeBytes: 22 * GB })])).toBeNull();
  });
});

describe("one choice, every file it implies", () => {
  test("the actual Inkling DFlash2 draft repository exposes its BF16 download", () => {
    const filename = "Inkling-2-Mini-DFlash2-Draft-BF16.gguf";
    const size = 1_002_166_976;
    const files = groupRepoFiles([repoFile(filename, size)]);
    expect(quantChoices(files, VRAM_32GB)).toEqual([]);
    const choices = downloadChoices(files, VRAM_32GB);
    expect(choices).toHaveLength(1);
    expect(choices[0]).toMatchObject({ file: { path: filename, quantization: "BF16", sizeBytes: size, role: "auxiliary" }, verdict: "unverified", recommended: false });
    expect(companionLabel(choices[0].file)).toBe("Speculative draft");
    const repo = result({ hfRepo: "ufrik/Inkling-2-Mini-Dflash2-GGUF" });
    expect(downloadJobsFor(repo, choices[0].file, null)).toEqual([{
      downloadId: `${repo.id}:${filename}`, hfRepo: repo.hfRepo, modelName: repo.name,
      quantization: "BF16", filename, sizeBytes: size,
    }]);
  });

  test("mixed repositories expose every companion without changing main-weight recommendations", () => {
    const files = groupRepoFiles([
      repoFile("Model-MTP-Q4_K_M.gguf", 20 * GB),
      repoFile("mtp/Model-Q8_0.gguf", GB),
      repoFile("DFlash2-Model-BF16.gguf", GB),
      repoFile("dspark-Model-Q4_0.gguf", GB),
      repoFile("mmproj-F16.gguf", 2 * GB),
      repoFile("Model-tokenizer.gguf", 5000),
      repoFile("imatrix.gguf", 10000),
    ]);
    const choices = downloadChoices(files, VRAM_32GB, null, 2 * GB);
    expect(choices).toHaveLength(7);
    expect(choices[0].file.name).toBe("Model-MTP-Q4_K_M.gguf");
    expect(choices.filter((choice) => choice.recommended).map((choice) => choice.file.name)).toEqual(["Model-MTP-Q4_K_M.gguf"]);
    expect(choices.slice(1).every((choice) => choice.verdict === "unverified" && !choice.recommended)).toBe(true);
    expect(choices.slice(1).map((choice) => companionLabel(choice.file)).sort()).toEqual([
      "Auxiliary GGUF", "Auxiliary GGUF", "Speculative draft", "Speculative draft", "Speculative draft", "Vision projector",
    ]);
    const projector = projectorFor(files);
    for (const choice of choices.slice(1)) {
      expect(downloadJobsFor(result({ vision: true }), choice.file, projector).map((job) => job.filename)).toEqual(choice.file.parts);
    }
    expect(downloadJobsFor(result({ vision: true }), choices[0].file, projector).map((job) => job.filename)).toEqual([
      "Model-MTP-Q4_K_M.gguf", "mmproj-F16.gguf",
    ]);
  });

  test("projector-only and split draft repositories remain downloadable", () => {
    const projector = downloadChoices(groupRepoFiles([repoFile("mmproj-F16.gguf", GB)]), VRAM_32GB);
    expect(projector).toHaveLength(1);
    expect(companionLabel(projector[0].file)).toBe("Vision projector");
    const choices = downloadChoices(groupRepoFiles([
      repoFile("draft/Model-BF16-00002-of-00002.gguf", GB),
      repoFile("draft/Model-BF16-00001-of-00002.gguf", GB),
    ]), VRAM_32GB);
    expect(choices).toHaveLength(1);
    expect(companionLabel(choices[0].file)).toBe("Speculative draft");
    expect(downloadJobsFor(result(), choices[0].file, null).map((job) => job.filename)).toEqual([
      "draft/Model-BF16-00001-of-00002.gguf", "draft/Model-BF16-00002-of-00002.gguf",
    ]);
    expect(downloadChoices([], VRAM_32GB)).toEqual([]);
  });

  test("a split quant downloads every part, in order", () => {
    const jobs = downloadJobsFor(
      result(),
      gguf({
        name: "Q8_0-00001-of-00003.gguf",
        path: "Q8_0/Model-00001-of-00003.gguf",
        sizeBytes: 80 * GB,
        quantization: "Q8_0",
        parts: [
          "Q8_0/Model-00001-of-00003.gguf",
          "Q8_0/Model-00002-of-00003.gguf",
          "Q8_0/Model-00003-of-00003.gguf",
        ],
      }),
      null,
    );
    expect(jobs.map((job) => job.filename)).toEqual([
      "Q8_0/Model-00001-of-00003.gguf",
      "Q8_0/Model-00002-of-00003.gguf",
      "Q8_0/Model-00003-of-00003.gguf",
    ]);
    // The group's size belongs to the group, not to each part of it.
    expect(jobs.every((job) => job.sizeBytes === null)).toBe(true);
    expect(new Set(jobs.map((job) => job.downloadId)).size).toBe(3);
  });

  test("a vision model brings its projector", () => {
    const jobs = downloadJobsFor(
      result({ vision: true }),
      gguf({ name: "Q4_K_M.gguf", sizeBytes: 22 * GB }),
      gguf({ name: "mmproj-F16.gguf", sizeBytes: 1.5 * GB, quantization: "F16", role: "projector" }),
    );
    expect(jobs).toHaveLength(2);
    expect(jobs[1].filename).toBe("mmproj-F16.gguf");
    expect(jobs[0].sizeBytes).toBe(22 * GB);
  });
});

describe("ordering and units", () => {
  test("relevance leaves the hub's order alone; the others do not", () => {
    const results = [
      result({ id: "a", downloads: 10, updatedAt: "2026-01-01T00:00:00Z" }),
      result({ id: "b", downloads: 900_000, updatedAt: "2025-01-01T00:00:00Z" }),
    ];
    expect(sortResults(results, "relevance").map((entry) => entry.id)).toEqual(["a", "b"]);
    expect(sortResults(results, "downloads").map((entry) => entry.id)).toEqual(["b", "a"]);
    expect(sortResults(results, "recent").map((entry) => entry.id)).toEqual(["a", "b"]);
  });

  test("counts, parameters and context read as scale", () => {
    expect(formatCompact(872_724)).toBe("873K");
    expect(formatCompact(1_200_000)).toBe("1.2M");
    expect(formatCompact(0)).toBe("0");
    expect(formatParams(30_500_000_000)).toBe("31B");
    expect(formatParams(3_800_000_000)).toBe("3.8B");
    expect(formatParams(null)).toBeNull();
    expect(formatContext(262_144)).toBe("256K");
    expect(formatContext(null)).toBeNull();
  });

  test("recency is stated in days until days stop meaning anything", () => {
    const now = Date.parse("2026-08-18T00:00:00Z");
    expect(relativeTime("2026-08-17T00:00:00Z", now)).toBe("1 day ago");
    expect(relativeTime("2026-08-14T00:00:00Z", now)).toBe("4 days ago");
    expect(relativeTime("2026-04-18T00:00:00Z", now)).toBe("4 months ago");
    expect(relativeTime(null, now)).toBeNull();
  });
});
