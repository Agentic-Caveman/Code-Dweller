import { describe, expect, test } from "bun:test";
import {
  ARCH_SOURCE_SHA256,
  ARCH_SOURCE_URL,
  CURATED_LLM_ARCHITECTURES,
  RUNTIME_SOURCE_COMMIT,
  assertRepoCompatibility,
  findCompleteWeightSets,
  loadPinnedArchitectures,
  parsePinnedArchitectures,
  verifyCatalog,
  verifyPick,
} from "../scripts/verify-curated-gguf.mjs";

const repo = "example/Model-GGUF";
const pick = { id: "example", hf_org: "example", hf_repo: repo };
const architectures = new Set(["qwen35", "deepseek4", "kimi-k3"]);
const oid = "a".repeat(64);
const mb = 1024 * 1024;
const model = {
  id: repo,
  private: false,
  gated: false,
  gguf: { architecture: "qwen35" },
};
const weight = (path: string, bytes = 20 * mb) => ({
  path,
  type: "file",
  size: bytes,
  lfs: { size: bytes, oid },
});
const shard = (n: number, total: number, folder = "Q4_K_M") =>
  weight(`${folder}/Model-Q4_K_M-${String(n).padStart(5, "0")}-of-${String(total).padStart(5, "0")}.gguf`);

function mockHF(metadata: object, tree: unknown, status = 200) {
  const calls: string[] = [];
  const fetchImpl = async (url: string) => {
    calls.push(url);
    return new Response(JSON.stringify(url.includes("/tree/") ? tree : metadata), {
      status,
      headers: { "Content-Type": "application/json" },
    });
  };
  return { fetchImpl, calls };
}

describe("pinned published llama.cpp v0.8.0 compatibility source", () => {
  test("fixes the precise upstream source commit and fingerprint", () => {
    expect(RUNTIME_SOURCE_COMMIT).toBe("8642541b255bfb5dc39cd351a178be09013a55d6");
    expect(ARCH_SOURCE_URL).toContain(`/${RUNTIME_SOURCE_COMMIT}/src/llama-arch.cpp`);
    expect(ARCH_SOURCE_SHA256).toMatch(/^[a-f0-9]{64}$/);
    expect(CURATED_LLM_ARCHITECTURES.has("deepseek4")).toBe(true);
    expect(CURATED_LLM_ARCHITECTURES.has("deepseek41")).toBe(false);
    expect(CURATED_LLM_ARCHITECTURES.has("clip")).toBe(false);
  });
  test("refuses fabricated, missing and drifted source maps", async () => {
    expect(() => parsePinnedArchitectures("")).toThrow(/hash mismatch/);
    expect(() => parsePinnedArchitectures('{ LLM_ARCH_DEEPSEEK41, "deepseek41" },')).toThrow(/hash mismatch/);
    const fake = async () => new Response('    { LLM_ARCH_QWEN35, "qwen35" },');
    await expect(loadPinnedArchitectures(fake as typeof fetch)).rejects.toThrow(/hash mismatch/);
  });
  test("fails closed when pinned source cannot be fetched", async () => {
    await expect(loadPinnedArchitectures(async () => new Response("", { status: 404 })))
      .rejects.toThrow(/HTTP 404/);
  });
});

describe("HF model metadata requirements", () => {
  test("uses actual HF .gguf.architecture and requires explicit anonymous access", () => {
    expect(assertRepoCompatibility(pick, model, architectures)).toBe("qwen35");
    for (const gated of ["auto", true, undefined]) {
      expect(() => assertRepoCompatibility(pick, { ...model, gated }, architectures)).toThrow(/gated/);
    }
    for (const privacy of [true, undefined]) {
      expect(() => assertRepoCompatibility(pick, { ...model, private: privacy }, architectures)).toThrow(/private/);
    }
  });
  test("rejects missing, unknown or newer architecture, regardless of GGUF repo suffix", () => {
    expect(() => assertRepoCompatibility(pick, { ...model, gguf: undefined }, architectures)).toThrow(/missing GGUF/);
    for (const arch of ["deepseek41", "glm5-next", "deepseek2", "not-a-real-arch"]) {
      expect(() => assertRepoCompatibility(pick, {
        ...model, gguf: { architecture: arch },
      }, architectures)).toThrow(/unsupported by pinned llama.cpp/);
    }
    expect(assertRepoCompatibility(pick, { ...model, gguf: { architecture: "deepseek4" } }, architectures))
      .toBe("deepseek4");
    expect(() => assertRepoCompatibility(pick, {
      ...model, gguf: { architecture: "clip" },
    }, new Set([...architectures, "clip"]))).toThrow(/not been reviewed as a curated language model/);
  });
  test("rejects mismatched metadata identity, org and malformed repo ids", () => {
    expect(() => assertRepoCompatibility(pick, { ...model, id: "other/Model-GGUF" }, architectures))
      .toThrow(/exact repository/);
    expect(() => assertRepoCompatibility({ ...pick, hf_org: "another" }, model, architectures))
      .toThrow(/invalid curated/);
    expect(() => assertRepoCompatibility({ ...pick, hf_repo: "oops" }, model, architectures))
      .toThrow(/invalid curated/);
  });
  test("rejects gated metadata before even requesting files", async () => {
    const { fetchImpl, calls } = mockHF({ ...model, gated: "auto" }, [weight("Model-Q4_K_M.gguf")]);
    await expect(verifyPick(pick, architectures, fetchImpl as typeof fetch)).rejects.toThrow(/gated/);
    expect(calls).toHaveLength(1);
    expect(calls[0]).toBe(`https://huggingface.co/api/models/${repo}`);
  });
});

describe("actual primary GGUF weights and shard integrity", () => {
  test("accepts single verified LFS GGUF and complete numbered shards", () => {
    expect(findCompleteWeightSets([weight("Model-Q4_K_M.gguf")])).toHaveLength(1);
    const found = findCompleteWeightSets([shard(2, 3), shard(1, 3), shard(3, 3)]);
    expect(found).toHaveLength(1);
    expect(found[0].parts).toEqual([shard(1, 3).path, shard(2, 3).path, shard(3, 3).path]);
    expect(found[0].sizeBytes).toBe(60 * mb);
  });
  test("requires all shards in same variant/directory, with valid numbering", () => {
    expect(findCompleteWeightSets([shard(1, 3), shard(3, 3)])).toEqual([]);
    expect(findCompleteWeightSets([shard(1, 2, "Q4"), shard(2, 2, "Q5")])).toEqual([]);
    expect(findCompleteWeightSets([shard(1, 2), shard(1, 2)])).toEqual([]);
    expect(findCompleteWeightSets([shard(0, 2), shard(1, 2)])).toEqual([]);
    expect(findCompleteWeightSets([shard(1, 2000), shard(2, 2000)])).toEqual([]);
  });
  test("does not treat projector, imatrix, MTP, draft, tokenizer or metadata-only files as weights", () => {
    for (const path of [
      "mmproj-Model-BF16.gguf", "mm-proj/Model.gguf", "imatrix-Model.gguf",
      "MTP/Model-F16.gguf", "mtp-Model-Q8_0.gguf",
      "draft/Model-F16.gguf", "Model-DSpark-draft.gguf",
      "Model-tokenizer.gguf", "README.md",
    ]) {
      expect(findCompleteWeightSets([weight(path)])).toEqual([]);
    }
    expect(findCompleteWeightSets([{
      path: "Model-Q4_K_M.gguf", type: "file", size: 20 * mb,
    }])).toEqual([]);
    expect(findCompleteWeightSets([weight("Model-Q4_K_M.gguf", 1024)])).toEqual([]);
    expect(findCompleteWeightSets([{
      ...weight("Model-Q4_K_M.gguf"),
      lfs: { size: 20 * mb, oid: "unverified" },
    }])).toEqual([]);
    expect(findCompleteWeightSets([{
      ...weight("Model-Q4_K_M.gguf"),
      size: 21 * mb,
    }])).toEqual([]);
  });
  test("retains complete full-model quantizations containing MTP in their names", () => {
    const stem = "Qwen3.6-27B-Fable-Fus-711-UnHeretic-NM-DAU-NEO-MAX-NEO";
    expect(findCompleteWeightSets([
      weight(`${stem}-MTP-Q4_K_M.gguf`),
      weight(`${stem}-Q4_K_M.gguf`),
      weight("mtp-draft-Q8_0.gguf"),
    ])).toHaveLength(2);
  });
  test("accepts only after both HF metadata and complete real weights", async () => {
    const mocks = mockHF(model, [shard(2, 2), shard(1, 2)]);
    expect(await verifyPick(pick, architectures, mocks.fetchImpl as typeof fetch)).toEqual({
      repo, architecture: "qwen35", weightSets: 1,
    });
    expect(mocks.calls).toHaveLength(2);
    const missing = mockHF(model, [shard(1, 2)]);
    await expect(verifyPick(pick, architectures, missing.fetchImpl as typeof fetch))
      .rejects.toThrow(/no real LFS-backed/);
  });
});

describe("catalog is fail-closed", () => {
  const catalog = Array.from({ length: 15 }, (_, i) => ({
    id: `id-${i}`, hf_org: "example", hf_repo: `example/Model-${i}-GGUF`,
  }));
  const logger = { log: () => {}, error: () => {} };
  test("accepts 15 distinct complete, ungated supported models", async () => {
    const mock = async (url: string) => {
      const id = url.split("/api/models/")[1]?.split("/tree/main")[0];
      return new Response(JSON.stringify(url.includes("/tree/")
        ? [weight("Model-Q4_K_M.gguf")]
        : { ...model, id }));
    };
    const results = await verifyCatalog(catalog, architectures, mock as typeof fetch, logger);
    expect(results).toHaveLength(15);
  });
  test("one unsupported architecture or gated repo makes whole gate fail", async () => {
    for (const invalid of [{ gated: "auto" }, { gguf: { architecture: "deepseek41" } }]) {
      const mock = async (url: string) => {
        const id = url.split("/api/models/")[1]?.split("/tree/main")[0];
        return new Response(JSON.stringify(url.includes("/tree/")
          ? [weight("Model-Q4_K_M.gguf")]
          : { ...model, id, ...(id === catalog[8].hf_repo ? invalid : {}) }));
      };
      await expect(verifyCatalog(catalog, architectures, mock as typeof fetch, logger))
        .rejects.toThrow(/failed 1\/15 strict runtime preflight/);
    }
  });
  test("requires exactly 15 unique curated entries", async () => {
    await expect(verifyCatalog(catalog.slice(1), architectures, fetch, logger))
      .rejects.toThrow(/exactly 15/);
    await expect(verifyCatalog([...catalog.slice(0, 14), catalog[0]], architectures, fetch, logger))
      .rejects.toThrow(/distinct/);
  });
});
