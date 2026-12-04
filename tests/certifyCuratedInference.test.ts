// All servers and HTTP in this file are TEST DOUBLES. Passing these tests is
// NOT a model certification. Production always uses a real hashed llama-server.
import { afterAll, describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { spawnSync } from "node:child_process";
import { EventEmitter } from "node:events";
import { mkdtempSync, readFileSync, realpathSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import {
  RUNTIME_COMMIT, RUNTIME_IDENTITY, DEFAULT_LIMITS,
  normalizeLimits, validateManifest, validateModelReceipts,
  validateChatResponse, launchArgs, parseCli,
  executeModel, runCertification,
  verifyRuntime,
} from "../scripts/certify-curated-inference.mjs";

const temp = realpathSync.native(mkdtempSync(join(tmpdir(), "codedweller-certify-tests-")));
afterAll(() => rmSync(temp, { recursive: true, force: true }));
const fakeServer = join(temp, "pinned", "llama-server.exe");
const size = 1024 * 1024;
const payload = Buffer.alloc(size);
payload.write("GGUF", 0, "ascii");
payload.writeUInt32LE(3, 4);
payload.writeBigUInt64LE(1n, 8);
payload.writeBigUInt64LE(1n, 16);
payload.writeBigUInt64LE(20n, 24);
payload.write("general.architecture", 32);
payload.writeUInt32LE(8, 52);
payload.writeBigUInt64LE(6n, 56);
payload.write("qwen35", 64);
const digest = createHash("sha256").update(payload).digest("hex");
const oid = digest;
const picks = Array.from({ length: 20 }, (_, i) => ({
  id: `pick-${i}`, hf_repo: `example/Model-${i}-GGUF`,
}));
for (let i = 0; i < picks.length; i++) {
  writeFileSync(join(temp, `model-${i}.gguf`), payload);
}
const manifest = {
  schemaVersion: 1,
  models: picks.map((pick, i) => ({
    id: pick.id,
    repo: pick.hf_repo,
    revision: "a".repeat(40),
    firstShard: join(temp, `model-${i}.gguf`),
    files: [{
      path: join(temp, `model-${i}.gguf`),
      hfPath: `model-${i}.gguf`, bytes: size, sha256: digest,
    }],
  })),
};
const runtime = {
  root: temp, binary: fakeServer, binarySha256: digest,
  upstreamCommit: RUNTIME_COMMIT, identitySha256: RUNTIME_IDENTITY,
};
const mockVerifyRuntime = async () => runtime;
const noSleep = async () => {};

function fakeProcess(args: string[], onKill?: () => void) {
  const child = new EventEmitter() as EventEmitter & {
    stdout: EventEmitter; stderr: EventEmitter; pid: number;
    kill: (signal: string) => boolean;
  };
  child.stdout = new EventEmitter();
  child.stderr = new EventEmitter();
  child.pid = 9512;
  child.kill = (_signal) => {
    onKill?.();
    queueMicrotask(() => child.emit("close", 0, null));
    return true;
  };
  return child;
}

function testDependencies(overrides: {
  invalidHealth?: boolean;
  badAlias?: boolean;
  failedCompletion?: boolean;
  gated?: boolean;
  redacted?: boolean;
  privateRepo?: boolean;
  architecture?: string;
  pipeline?: string;
  sourceArchitectures?: string[];
  mismatchOid?: boolean;
  runServerExit?: boolean;
  noHealth?: boolean;
} = {}) {
  const calls: { spawn: number; requests: string[]; kills: number; args: string[][] } = {
    spawn: 0, requests: [], kills: 0, args: [],
  };
  let lastAlias = "";
  const spawnImpl = (_binary: string, args: string[], options: any) => {
    calls.spawn++;
    calls.args.push(args);
    expect(options.shell).toBe(false);
    expect(options.cwd).toBe(join(temp, "pinned"));
    lastAlias = args[args.indexOf("--alias") + 1];
    const child = fakeProcess(args, () => calls.kills++);
    if (overrides.runServerExit) queueMicrotask(() => child.emit("close", 1, null));
    return child;
  };
  const fetchImpl = async (url: string, options: any) => {
    calls.requests.push(url);
    if (url.startsWith("https://huggingface.co/api/models/")) {
      const revisionMatch = /\/api\/models\/(.+?)\/revision\/(.+)$/.exec(url);
      const treeMatch = /\/api\/models\/(.+?)\/tree\/(.+?)\?/.exec(url);
      if (revisionMatch) {
        return Response.json({
          id: revisionMatch[1], sha: revisionMatch[2],
          gated: overrides.gated ? "auto" : false, private: overrides.privateRepo ?? false,
          gguf: { architecture: overrides.architecture ?? "qwen35" },
          pipeline_tag: overrides.pipeline,
        });
      }
      const index = Number(treeMatch?.[1]?.match(/Model-(\d+)-GGUF/)?.[1]);
      const hash = overrides.mismatchOid ? "b".repeat(64) : oid;
      const pointer = Buffer.from(`version https://git-lfs.github.com/spec/v1\noid sha256:${hash}\nsize ${size}\n`);
      return Response.json([{
        type: "file", path: `model-${index}.gguf`, size,
        oid: createHash("sha1").update(`blob ${pointer.length}\0`).update(pointer).digest("hex"),
        lfs: { size, oid: overrides.redacted ? "*".repeat(64) : hash, pointerSize: pointer.length },
      }]);
    }
    expect(options?.headers?.Authorization).toMatch(/^Bearer [a-f0-9]+$/);
    if (url.endsWith("/health"))
      return Response.json({ status: overrides.noHealth ? "loading" : "ok" });
    if (url.endsWith("/v1/models"))
      return Response.json({ data: [{ id: overrides.badAlias ? "stale-old-server" : lastAlias }] });
    if (url.endsWith("/v1/chat/completions")) {
      const request = JSON.parse(options.body);
      expect(request.model).toBe(lastAlias);
      return Response.json({
        object: "chat.completion", model: lastAlias,
        choices: [{
          message: { role: "assistant", content: overrides.failedCompletion ? "" : "READY" },
          finish_reason: "stop",
        }],
        usage: { completion_tokens: 2 },
      });
    }
    throw new Error(`unexpected network access: ${url}`);
  };
  return {
    calls, fetchImpl, spawnImpl, portImpl: async () => 25001,
    sleepImpl: noSleep, verifyRuntimeImpl: mockVerifyRuntime,
    loadArchitecturesImpl: async (_fetch: unknown, _lock: unknown, lanes: string[]) => {
      expect(lanes).toEqual(["cuda"]);
      return new Set(overrides.sourceArchitectures ?? ["qwen35", "deepseek41", "lfm3", "llama", "clip", "bert"]);
    },
  };
}

describe("20-model manifest and receipt validation", () => {
  test("demands all 20 unique catalog entries with matching exact id and repo", () => {
    expect(validateManifest(manifest, picks)).toHaveLength(20);
    expect(() => validateManifest({ ...manifest, models: manifest.models.slice(1) }, picks))
      .toThrow(/all 20/);
    expect(() => validateManifest(manifest, picks.slice(1))).toThrow(/exactly 20/);
    expect(() => validateManifest({ ...manifest, models: [
      { ...manifest.models[0], repo: "example/Another-GGUF" }, ...manifest.models.slice(1),
    ] }, picks)).toThrow(/mismatch/);
    expect(() => validateManifest({ ...manifest, models: [
      manifest.models[1], manifest.models[0], ...manifest.models.slice(2),
    ] }, picks)).toThrow(/mismatch/);
  });

  test("strict complete ordered split GGUF and no auxiliary shards", () => {
    const first = join(temp, "shard-00001-of-00002.gguf");
    const second = join(temp, "shard-00002-of-00002.gguf");
    const sharded = {
      ...manifest.models[0], firstShard: first,
      files: [
        { path: first, hfPath: "Q4/shard-00001-of-00002.gguf", bytes: size, sha256: digest },
        { path: second, hfPath: "Q4/shard-00002-of-00002.gguf", bytes: size, sha256: digest },
      ],
    };
    expect(validateModelReceipts(sharded, picks[0]).files).toHaveLength(2);
    expect(() => validateModelReceipts({ ...sharded, files: sharded.files.slice(0, 1) }, picks[0]))
      .toThrow(/complete N/);
    expect(() => validateModelReceipts({ ...sharded, files: [
      sharded.files[1], sharded.files[0],
    ] }, picks[0])).toThrow(/firstShard/);
    expect(() => validateModelReceipts({ ...sharded, files: [
      sharded.files[0], { ...sharded.files[1], hfPath: "Q5/shard-00002-of-00002.gguf" },
    ] }, picks[0])).toThrow(/matching ordered set/);
    expect(() => validateModelReceipts({
      ...manifest.models[0],
      files: [{ ...manifest.models[0].files[0], hfPath: "MTP/model-0.gguf" }],
    }, picks[0])).toThrow(/auxiliary/);
    expect(() => validateModelReceipts({
      ...manifest.models[0],
      files: [{ ...manifest.models[0].files[0], hfPath: "Model.imatrix.gguf" }],
    }, picks[0])).toThrow(/auxiliary/);
  });
  test("rejects malformed or missing local file receipts before execution", () => {
    expect(() => validateModelReceipts({
      ...manifest.models[0], firstShard: "relative.gguf",
    }, picks[0])).toThrow(/absolute model path/);
    expect(() => validateModelReceipts({
      ...manifest.models[0], files: [{ ...manifest.models[0].files[0], sha256: "oops" }],
    }, picks[0])).toThrow(/SHA-256/);
    expect(() => validateModelReceipts({
      ...manifest.models[0], files: [{ ...manifest.models[0].files[0], path: join(temp, "wrong-name.gguf") }],
    }, picks[0])).toThrow(/filename differs/);
  });
});

describe("real server response contract", () => {
  test("requires actual decoded visible content, exact alias and normal stopping", () => {
    const response = {
      object: "chat.completion", model: "unique-alias",
      choices: [{ message: { role: "assistant", content: "READY" }, finish_reason: "stop" }],
      usage: { completion_tokens: 2 },
    };
    expect(validateChatResponse(response, "unique-alias")).toMatchObject({
      outputLength: 5, decodedTokens: 2, finishReason: "stop",
    });
    expect(() => validateChatResponse({ ...response, model: "wrong" }, "unique-alias")).toThrow(/wrong-model/);
    expect(() => validateChatResponse({ ...response, choices: [{
      message: { role: "assistant", content: "" }, finish_reason: "stop",
    }] }, "unique-alias")).toThrow(/visible/);
    expect(() => validateChatResponse({ ...response, choices: [{
      message: { role: "assistant", content: "READY" }, finish_reason: "length",
    }] }, "unique-alias")).toThrow(/truncated/);
    expect(() => validateChatResponse({ ...response, usage: { completion_tokens: 0 } }, "unique-alias"))
      .toThrow(/no evidence/);
  });

  test("launch never shells, uses pinned absolute binary and unique alias/token", async () => {
    const mocks = testDependencies();
    const evidence = await executeModel(fakeServer, manifest.models[0], DEFAULT_LIMITS, mocks);
    expect(evidence).toMatchObject({ decodedTokens: 2, health: "ok", inventoryAliasVerified: true });
    expect(mocks.calls.spawn).toBe(1);
    expect(mocks.calls.kills).toBe(1);
    const args = mocks.calls.args[0];
    expect(args).toContain("--api-key");
    expect(args).toContain("--alias");
    expect(args).toContain("--no-warmup");
    expect(args).toContain("--offline");
    expect(args).toContain("--n-gpu-layers");
    expect(args).toContain(manifest.models[0].firstShard);
    expect(args[args.indexOf("--n-gpu-layers") + 1]).toBe("0");
  });

  test("wrong-alias server and failed completion cannot certify", async () => {
    for (const options of [{ badAlias: true }, { failedCompletion: true }, { runServerExit: true }]) {
      const mocks = testDependencies(options);
      await expect(executeModel(fakeServer, manifest.models[0], DEFAULT_LIMITS, mocks))
        .rejects.toThrow();
      expect(mocks.calls.spawn).toBe(1);
    }
  });
  test("a hung HTTP generation times out and kills its exact child", async () => {
    const mocks = testDependencies();
    const baseFetch = mocks.fetchImpl;
    const neverCompletes = (url: string, options: any) =>
      url.endsWith("/v1/chat/completions") ? new Promise<Response>(() => {}) : baseFetch(url, options);
    await expect(executeModel(fakeServer, manifest.models[0], {
      ...DEFAULT_LIMITS, generationSeconds: 1,
    }, { ...mocks, fetchImpl: neverCompletes })).rejects.toThrow(/timed out/);
    expect(mocks.calls.spawn).toBe(1);
    expect(mocks.calls.kills).toBe(1);
  });
});

describe("bounded fail-closed execution report", () => {
  test("all 20 passes require 20 individually spawned and completed server responses", async () => {
    const mock = testDependencies();
    const report = await runCertification({
      manifest, catalog: picks, lock: {}, runtimeRoot: temp,
      limits: { maxModelGiB: 1, maxTotalHashGiB: 1 },
      ...mock,
    });
    expect(report.status).toBe("PASS");
    expect(report.models).toHaveLength(20);
    expect(report.models.every((entry: any) => entry.status === "PASS")).toBe(true);
    expect(report.models[0].evidence.files[0].sha256).toBe(digest);
    expect(report.models[0].evidence.architecture).toBe("qwen35");
    expect(report.runtime?.identitySha256).toBe(RUNTIME_IDENTITY);
    expect(report.runtime?.binarySha256).toBe(digest);
    expect(report.models.map((entry: any) => entry.revision)).toEqual(
      Array.from({ length: 20 }, () => "a".repeat(40)),
    );
    expect(report.models[0].declaredReceipts[0].sha256).toBe(digest);
    expect(mock.calls.spawn).toBe(20);
    expect(mock.calls.kills).toBe(20);
    expect(report.caveats.join(" ")).toContain("not prove");
  });

  test("certification admits source-supported architectures without a curated allowlist", async () => {
    for (const architecture of ["deepseek41", "lfm3", "llama", "future-chat"]) {
      const mock = testDependencies({ architecture, sourceArchitectures: [architecture] });
      const report = await runCertification({ manifest, catalog: picks, lock: {}, runtimeRoot: temp,
        limits: { maxModelGiB: 1, maxTotalHashGiB: 1 }, ...mock });
      expect(report.status).toBe("PASS");
      expect(report.models[0].evidence.architecture).toBe(architecture);
      expect(mock.calls.spawn).toBe(20);
    }
  });
  test("certification resolves projector repository metadata using the exact local primary shard", async () => {
    const mock = testDependencies({ architecture: "clip" });
    const report = await runCertification({ manifest, catalog: picks, lock: {}, runtimeRoot: temp, ...mock });
    expect(report.status).toBe("PASS");
    expect(report.models[0].evidence.architecture).toBe("qwen35");
    expect(mock.calls.spawn).toBe(20);
  });
  test("certification rejects unsupported architectures, projectors, and embedding models before execution", async () => {
    for (const options of [{ architecture: "gigachat4", sourceArchitectures: ["lfm3"] }, { architecture: "clip", sourceArchitectures: ["clip"] }, { architecture: "bert", sourceArchitectures: ["bert"] }, { architecture: "llama", pipeline: "feature-extraction" }]) {
      const mock = testDependencies(options);
      const report = await runCertification({ manifest, catalog: picks, lock: {}, runtimeRoot: temp, ...mock });
      expect(report.status).toBe("FAIL");
      expect(mock.calls.spawn).toBe(0);
    }
  });
  test("certification refuses a missing or unverified architecture source", async () => {
    const mock = testDependencies();
    const report = await runCertification({ manifest, catalog: picks, lock: {}, runtimeRoot: temp, ...mock,
      loadArchitecturesImpl: async () => { throw new Error("architecture source hash mismatch"); } });
    expect(report.status).toBe("FAIL");
    expect(report.failures.join(" ")).toContain("architecture source hash mismatch");
    expect(mock.calls.spawn).toBe(0);
  });
  test("missing actual model bytes fails before any process or HTTP call", async () => {
    const mock = testDependencies();
    const altered = structuredClone(manifest);
    altered.models[0].firstShard = join(temp, "does-not-exist.gguf");
    altered.models[0].files[0].path = altered.models[0].firstShard;
    altered.models[0].files[0].hfPath = "does-not-exist.gguf";
    const report = await runCertification({
      manifest: altered, catalog: picks, lock: {}, runtimeRoot: temp, ...mock,
    });
    expect(report.status).toBe("FAIL");
    expect(report.failures.join(" ")).toContain("file does not exist");
    expect(mock.calls.spawn).toBe(0);
    expect(mock.calls.requests).toHaveLength(0);
  });

  test("no binary certification from an unverified runtime", async () => {
    const mock = testDependencies();
    const report = await runCertification({
      manifest, catalog: picks, lock: {}, runtimeRoot: temp, ...mock,
      verifyRuntimeImpl: async () => { throw new Error("old/unpinned executable"); },
    });
    expect(report.status).toBe("FAIL");
    expect(report.failures.join(" ")).toContain("old/unpinned");
    expect(mock.calls.spawn).toBe(0);
    await expect(verifyRuntime(temp, {
      schemaVersion: 1, component: "llama-runtime", lane: "cuda",
      upstreamCommit: "old-llama-build", componentSha256: "f".repeat(64),
      identityScheme: "artifact-v2", files: [],
    })).rejects.toThrow(/not the pinned published CUDA artifact/);
  });

  test("gated HF revisions require the same verified local bytes and inference as open repos", async () => {
    for (const redacted of [false, true]) {
      const mock = testDependencies({ gated: true, redacted });
      const report = await runCertification({ manifest, catalog: picks, lock: {}, runtimeRoot: temp, ...mock });
      expect(report.status).toBe("PASS");
      expect(report.models.every((m) => m.evidence.access === "authorization-required")).toBe(true);
      expect(mock.calls.spawn).toBe(20);
    }
  });

  test("private HF revision, wrong LFS oid, or changed local bytes fail without a success", async () => {
    for (const mutation of [{ privateRepo: true }, { gated: true, mismatchOid: true }, { gated: true, redacted: true, mismatchOid: true }, { redacted: true }, { mismatchOid: true }]) {
      const mock = testDependencies(mutation);
      const report = await runCertification({
        manifest, catalog: picks, lock: {}, runtimeRoot: temp, ...mock,
      });
      expect(report.status).toBe("FAIL");
      expect(report.models[0].status).toBe("FAIL");
      expect(report.models[1].status).toBe("NOT_RUN");
      expect(mock.calls.spawn).toBe(0);
    }
    const mock = testDependencies();
    const tampered = structuredClone(manifest);
    tampered.models[0].files[0].sha256 = "b".repeat(64);
    // HF checks are pinned too; make them agree so local hash still rejects.
    const report = await runCertification({
      manifest: tampered, catalog: picks, lock: {}, runtimeRoot: temp, ...mock,
    });
    expect(report.status).toBe("FAIL");
  });

  test("no PASS when any model returns an empty completion", async () => {
    const mock = testDependencies({ failedCompletion: true });
    const report = await runCertification({
      manifest, catalog: picks, lock: {}, runtimeRoot: temp, ...mock,
    });
    expect(report.status).toBe("FAIL");
    expect(report.models[0].status).toBe("FAIL");
    expect(report.models[1].status).toBe("NOT_RUN");
    expect(mock.calls.spawn).toBe(1);
    expect(mock.calls.kills).toBe(1);
  });

  test("safety budgets fail before startup or hashing giant models", async () => {
    const mocked = testDependencies();
    const bad = structuredClone(manifest);
    bad.models[0].files[0].bytes = 2000 * (1024 ** 3);
    const report = await runCertification({
      manifest: bad, catalog: picks, lock: {}, runtimeRoot: temp, ...mocked,
    });
    expect(report.status).toBe("FAIL");
    expect(report.failures.join(" ")).toMatch(/maxModelGiB/);
    expect(mocked.calls.spawn).toBe(0);
    expect(mocked.calls.requests).toHaveLength(0);
    expect(() => normalizeLimits({ startupSeconds: 0 })).toThrow(/between/);
    expect(() => normalizeLimits({ gpuLayers: 1000 })).toThrow(/between/);
  });
});

describe("CLI misuse is rejected rather than silently downgrading", () => {
  test("help is standalone; all positional paths and option integers required", () => {
    expect(parseCli(["--help"])).toEqual({ help: true });
    expect(() => parseCli([])).toThrow(/manifestPath/);
    expect(() => parseCli(["--manifest", "relative.json"])).toThrow(/manifestPath/);
    expect(() => parseCli(["--unknown", "bad"])).toThrow(/unknown/);
    expect(() => parseCli(["--max-model-gib", "unlimited"])).toThrow(/invalid integer/);
  });
  test("launchArgs never includes a remote download flag", () => {
    const args = launchArgs(join(temp, "model-1.gguf"), 20246, "alias", "token", DEFAULT_LIMITS);
    expect(args).not.toContain("--model-url");
    expect(args).not.toContain("--hf-repo");
    expect(args).toEqual(expect.arrayContaining(["--host", "127.0.0.1", "--model"]));
  });
  test("real Bun CLI with zero installed model weights writes JSON FAIL, never PASS", () => {
    const working = mkdtempSync(join(temp, "zero-weights-"));
    const realCatalog = JSON.parse(readFileSync(
      join(import.meta.dir, "../src-tauri/resources/recommended-models.json"), "utf8",
    ));
    const data = {
      schemaVersion: 1,
      models: realCatalog.map((pick: any, i: number) => ({
        id: pick.id, repo: pick.hf_repo, revision: "a".repeat(40),
        firstShard: join(working, `absent-${i}.gguf`),
        files: [{
          path: join(working, `absent-${i}.gguf`), hfPath: `absent-${i}.gguf`,
          bytes: size, sha256: digest,
        }],
      })),
    };
    const input = join(working, "receipts.json");
    const reportPath = join(working, "report.json");
    writeFileSync(input, JSON.stringify(data));
    const outcome = spawnSync(process.execPath, [
      join(import.meta.dir, "../scripts/certify-curated-inference.mjs"),
      "--manifest", input, "--runtime-root", working, "--report", reportPath,
    ], { encoding: "utf8", timeout: 10_000, windowsHide: true });
    expect(outcome.status).toBe(1);
    const result = JSON.parse(readFileSync(reportPath, "utf8"));
    expect(result.status).toBe("FAIL");
    expect(result.models).toHaveLength(20);
    expect(result.models.every((entry: any) => entry.status === "NOT_RUN")).toBe(true);
    expect(result.failures.join(" ")).toContain("file does not exist");
    expect(result.models[0].revision).toBe("a".repeat(40));
    expect(result.models[0].declaredReceipts[0].sha256).toBe(digest);
  });
});
