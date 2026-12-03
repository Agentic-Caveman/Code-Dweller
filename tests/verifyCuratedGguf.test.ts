import { describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { LOCK, LANES } from "../scripts/verify-published-llama-runtime.mjs";
import {
  ARCH_SOURCE_SHA256,
  ARCH_SOURCE_URL,
  assertPrimaryArchitecture,
  RUNTIME_SOURCE_COMMIT,
  assertRepoCompatibility,
  findCompleteWeightSets,
  matchesLfsReceipt,
  loadPinnedArchitectures,
  loadCatalogArchitectures,
  loadCandidateArchitectures,
  readGGUFArchitecture,
  GGUF_HEADER_LIMIT,
  parsePinnedArchitectures,
  verifyCatalog,
  verifyPick,
} from "../scripts/verify-curated-gguf.mjs";

const repo = "example/Model-GGUF";
const pick = { id: "example", hf_org: "example", hf_repo: repo };
const architectures = new Set(["qwen35", "deepseek4", "kimi-k3"]);
const oid = "a".repeat(64);
const revision = "b".repeat(40);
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

describe("pinned published llama.cpp compatibility sources", () => {
  test("fixes the precise upstream source commit and fingerprint", () => {
    expect(RUNTIME_SOURCE_COMMIT).toBe(LOCK.lanes.cuda.upstreamCommit);
    expect(ARCH_SOURCE_URL).toContain(`/${RUNTIME_SOURCE_COMMIT}/src/llama-arch.cpp`);
    expect(ARCH_SOURCE_SHA256).toMatch(/^[a-f0-9]{64}$/);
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

  test("intersects independently pinned architectures and fetches shared source only once", async () => {
    const lock = structuredClone(LOCK);
    const required = ["qwen35", "deepseek41", "lfm3", "llama", "clip"];
    const source = (names: string[]) => names.map((name, i) =>
      `    { LLM_ARCH_TEST_${i}, "${name}" },`).join("\n");
    const oldSource = source([...required, "old-extra"]);
    const newSource = source([...required, "new-extra"]);
    const oldCommit = "a".repeat(40), newCommit = "b".repeat(40);
    for (const lane of LANES) {
      const text = lane === "cuda" ? newSource : oldSource;
      Object.assign(lock.lanes[lane], {
        upstreamCommit: lane === "cuda" ? newCommit : oldCommit,
        upstreamTag: lane === "cuda" ? "b12815" : "v0.8.0",
        sourceArchitectureSha256: createHash("sha256").update(text).digest("hex"),
        sourceArchitectureCount: required.length + 1,
      });
    }
    const calls: string[] = [];
    const mock = async (url: string) => {
      calls.push(url);
      return new Response(url.includes(newCommit) ? newSource : oldSource);
    };
    expect(await loadPinnedArchitectures(mock as typeof fetch, lock)).toEqual(new Set(required));
    expect(calls).toHaveLength(2);
    calls.length = 0;
    expect(await loadPinnedArchitectures(mock as typeof fetch, lock, ["cuda"])).toEqual(new Set([...required, "new-extra"]));
    expect(calls).toHaveLength(1);
    expect(calls[0]).toContain(newCommit);
    const map = await loadCatalogArchitectures(mock as typeof fetch, lock);
    expect(map.get("cuda").has("new-extra")).toBe(true);
    expect(map.get("cpu").has("new-extra")).toBe(false);
    expect(await loadCandidateArchitectures(newCommit, createHash("sha256").update(newSource).digest("hex"), required.length + 1, mock as typeof fetch))
      .toEqual(new Map([[`candidate:${newCommit.slice(0, 12)}`, new Set([...required, "new-extra"])]]));
    await expect(loadCandidateArchitectures(newCommit, "f".repeat(64), required.length + 1, mock as typeof fetch)).rejects.toThrow(/hash mismatch/);
    lock.lanes.cpu.sourceArchitectureSha256 = "f".repeat(64);
    await expect(loadPinnedArchitectures(mock as typeof fetch, lock)).rejects.toThrow(/hash mismatch/);
  });
});

describe("HF model metadata requirements", () => {
  test("uses actual HF .gguf.architecture and accepts known public gating states", () => {
    expect(assertRepoCompatibility(pick, model, architectures)).toBe("qwen35");
    for (const gated of ["auto", "manual", true]) {
      expect(assertRepoCompatibility(pick, { ...model, gated }, architectures)).toBe("qwen35");
    }
    for (const gated of [undefined, "unknown", null]) {
      expect(() => assertRepoCompatibility(pick, { ...model, gated }, architectures)).toThrow(/unknown HF gating state/);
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
    }, new Set([...architectures, "clip"]))).toThrow(/not a primary chat language model/);
  });
  test("recognizes newly supported primary architectures without a curated allowlist", () => {
    const names = ["deepseek41", "lfm3", "llama", "future-chat"];
    const pinned = new Set(names);
    for (const arch of names) {
      expect(assertRepoCompatibility(pick, { ...model, gguf: { architecture: arch } }, pinned)).toBe(arch);
    }
    expect(assertPrimaryArchitecture({ gguf: { architecture: "lfm3" }, pipeline_tag: "any-to-any" }, pinned, repo)).toBe("lfm3");
  });
  test("recognized non-chat architectures and non-chat model roles remain excluded", () => {
    for (const arch of ["clip", "bert", "gemma-embedding", "llama-embed", "dflash", "eagle3", "gemma4-assistant", "qwen3tts", "kokoro"]) {
      expect(() => assertPrimaryArchitecture({ gguf: { architecture: arch } }, new Set([arch]), repo)).toThrow(/not a primary chat language model/);
    }
    expect(() => assertPrimaryArchitecture({ gguf: { architecture: "llama" }, pipeline_tag: "feature-extraction" }, new Set(["llama"]), repo)).toThrow(/not a primary chat language model/);
  });
  test("rejects mismatched metadata identity, org and malformed repo ids", () => {
    expect(() => assertRepoCompatibility(pick, { ...model, id: "other/Model-GGUF" }, architectures))
      .toThrow(/exact repository/);
    expect(() => assertRepoCompatibility({ ...pick, hf_org: "another" }, model, architectures))
      .toThrow(/invalid curated/);
    expect(() => assertRepoCompatibility({ ...pick, hf_repo: "oops" }, model, architectures))
      .toThrow(/invalid curated/);
  });
  test("checks gated public metadata and complete files without requesting credentials", async () => {
    for (const gated of ["auto", "manual", true]) {
      const { fetchImpl, calls } = mockHF({ ...model, gated, sha: revision }, [weight("Model-Q4_K_M.gguf")]);
      expect(await verifyPick(pick, architectures, fetchImpl as typeof fetch)).toEqual({ repo, architecture: "qwen35", weightSets: 1, access: "authorization-required" });
      expect(calls).toHaveLength(2);
      expect(calls[0]).toBe(`https://huggingface.co/api/models/${repo}`);
      const missing = mockHF({ ...model, gated, sha: revision }, [shard(1, 2)]);
      await expect(verifyPick(pick, architectures, missing.fetchImpl as typeof fetch)).rejects.toThrow(/no real LFS-backed/);
    }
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
  test("accepts only genuine redacted-pointer listings for known gated repositories", async () => {
    const file = weight("Model-Q4_K_M.gguf");
    const pointer = Buffer.from(`version https://git-lfs.github.com/spec/v1\noid sha256:${oid}\nsize ${file.size}\n`);
    const blob = createHash("sha1").update(`blob ${pointer.length}\0`).update(pointer).digest("hex");
    const redacted = { ...file, oid: blob, lfs: { ...file.lfs, oid: "*".repeat(64), pointerSize: pointer.length } };
    expect(findCompleteWeightSets([redacted])).toEqual([]);
    expect(findCompleteWeightSets([redacted], true)).toHaveLength(1);
    expect(findCompleteWeightSets([{ ...redacted, oid: "invalid" }], true)).toEqual([]);
    expect(findCompleteWeightSets([{ ...redacted, lfs: { ...redacted.lfs, pointerSize: 0 } }], true)).toEqual([]);
    expect(matchesLfsReceipt(redacted, file.size, oid, true)).toBe(true);
    expect(matchesLfsReceipt(redacted, file.size, "b".repeat(64), true)).toBe(false);
    expect(matchesLfsReceipt(redacted, file.size, oid, false)).toBe(false);
    const mocks = mockHF({ ...model, gated: "auto", sha: revision }, [redacted]);
    expect((await verifyPick(pick, architectures, mocks.fetchImpl as typeof fetch)).access).toBe("authorization-required");
    expect(mocks.calls[1]).toContain(`/tree/${revision}?`);
    const missingRevision = mockHF({ ...model, gated: "auto" }, [redacted]);
    await expect(verifyPick(pick, architectures, missingRevision.fetchImpl as typeof fetch)).rejects.toThrow(/missing immutable/);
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
      "mmproj-Model-BF16.gguf", "mm-proj/Model.gguf", "imatrix-Model.gguf", "Model.imatrix.gguf",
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
      repo, architecture: "qwen35", weightSets: 1, access: "public",
    });
    expect(mocks.calls).toHaveLength(2);
    const missing = mockHF(model, [shard(1, 2)]);
    await expect(verifyPick(pick, architectures, missing.fetchImpl as typeof fetch))
      .rejects.toThrow(/no real LFS-backed/);
  });
});

describe("primary GGUF header fallback", () => {
  const revision = "b".repeat(40);
  const u32 = (n: number) => { const b = Buffer.alloc(4); b.writeUInt32LE(n); return b; };
  const u64 = (n: number) => { const b = Buffer.alloc(8); b.writeBigUInt64LE(BigInt(n)); return b; };
  const str = (value: string) => Buffer.concat([u64(Buffer.byteLength(value)), Buffer.from(value)]);
  const header = (arch: string) => Buffer.concat([Buffer.from("GGUF"), u32(3), u64(2), u64(2),
    str("general.name"), u32(8), str("Example"), str("general.architecture"), u32(8), str(arch)]);
  test("reads actual architecture rather than strings in arbitrary bytes", () => {
    expect(readGGUFArchitecture(header("qwen35moe"))).toBe("qwen35moe");
    expect(() => readGGUFArchitecture(Buffer.from("general.architecture qwen35moe"))).toThrow();
    expect(() => readGGUFArchitecture(header("qwen35moe").subarray(0, 28))).toThrow(/truncated/);
  });
  test("reads bounded, immutable primary shard instead of projector or smaller draft", async () => {
    const primary = weight("Q4/Model-Q4.gguf");
    const tree = [weight("mmproj-model.gguf", 2 * mb), weight("Model-MTP-draft.gguf", 3 * mb), primary];
    const calls: string[] = [];
    const body = Buffer.alloc(GGUF_HEADER_LIMIT); header("qwen35moe").copy(body);
    const mock = async (url: string, init?: RequestInit) => {
      calls.push(url);
      if (url.includes("/resolve/")) {
        expect(url).toContain(`/resolve/${revision}/Q4/Model-Q4.gguf`);
        expect(new Headers(init?.headers).get("range")).toBe(`bytes=0-${GGUF_HEADER_LIMIT - 1}`);
        return new Response(body, { status: 206, headers: { "Content-Range": `bytes 0-${GGUF_HEADER_LIMIT - 1}/${primary.size}` } });
      }
      if (url.includes("/tree/")) { expect(url).toContain(`/tree/${revision}?`); return Response.json(tree); }
      return Response.json({ ...model, sha: revision, gguf: { architecture: "clip" } });
    };
    const map = new Map([["cuda", new Set(["qwen35moe"])], ["cpu", new Set(["qwen35"])]]);
    expect(await verifyPick(pick, map, mock as typeof fetch)).toEqual({ repo, architecture: "qwen35moe", weightSets: 1, access: "public", supportedLanes: ["cuda"] });
    expect(calls).toHaveLength(3);
    header("clip").copy(body);
    await expect(verifyPick(pick, new Set(["clip"]), mock as typeof fetch)).rejects.toThrow(/not a primary chat/);
    const ignoredRange = async (url: string, init?: RequestInit) => url.includes("/resolve/") ? new Response(body, { status: 200 }) : mock(url, init);
    await expect(verifyPick(pick, map, ignoredRange as typeof fetch)).rejects.toThrow(/did not honor bounded/);
  });
});

describe("catalog is fail-closed", () => {
  const catalog = Array.from({ length: 20 }, (_, i) => ({
    id: `id-${i}`, hf_org: "example", hf_repo: `example/Model-${i}-GGUF`,
  }));
  const logger = { log: () => {}, error: () => {} };
  test("accepts 20 distinct complete, supported public and gated models", async () => {
    const mock = async (url: string) => {
      const id = url.split("/api/models/")[1]?.split("/tree/")[0];
      return new Response(JSON.stringify(url.includes("/tree/")
        ? [weight("Model-Q4_K_M.gguf")]
        : { ...model, id, sha: revision, gated: id === catalog[8].hf_repo ? "auto" : false }));
    };
    const results = await verifyCatalog(catalog, architectures, mock as typeof fetch, logger);
    expect(results).toHaveLength(20);
    expect(results.filter((r) => r.access === "authorization-required")).toHaveLength(1);
  });
  test("one unsupported architecture, private repo or unknown gating state makes whole gate fail", async () => {
    for (const invalid of [{ private: true }, { gated: "unknown" }, { gguf: { architecture: "deepseek41" } }]) {
      const mock = async (url: string) => {
        const id = url.split("/api/models/")[1]?.split("/tree/")[0];
        return new Response(JSON.stringify(url.includes("/tree/")
          ? [weight("Model-Q4_K_M.gguf")]
          : { ...model, id, ...(id === catalog[8].hf_repo ? invalid : {}) }));
      };
      await expect(verifyCatalog(catalog, architectures, mock as typeof fetch, logger))
        .rejects.toThrow(/failed 1\/20 strict runtime preflight/);
    }
  });
  test("requires exactly 20 unique curated entries", async () => {
    await expect(verifyCatalog(catalog.slice(1), architectures, fetch, logger))
      .rejects.toThrow(/exactly 20/);
    await expect(verifyCatalog([...catalog.slice(0, 19), catalog[0]], architectures, fetch, logger))
      .rejects.toThrow(/distinct/);
  });
});
