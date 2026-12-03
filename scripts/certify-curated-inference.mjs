#!/usr/bin/env bun
// Real llama-server execution certification for ALL 20 MCC Explorer picks.
//
// No model downloads, speculative model substitution, old-runtime fallback,
// synthetic success, partial catalog passes, or unbounded server lifetimes.
//
// Usage:
// bun scripts/certify-curated-inference.mjs --runtime-root "E:\data\deps\llama-runtime" \
//   --manifest "E:\model-receipts.json" --report "E:\certification.json"
//
// Input manifest (schemaVersion: 1):
// {
//   "schemaVersion": 1,
//   "models": [
//     {
//       "id": "<exact catalog id>", "repo": "<exact catalog hf_repo>",
//       "revision": "<40-character HF repository commit>",
//       "firstShard": "<absolute existing model path>",
//       "files": [
//         {
//           "path": "<absolute local GGUF shard/model path>",
//           "hfPath": "<path within the HF repo, including quant folder>",
//           "bytes": 123456789,
//           "sha256": "<64 hex; must also equal the revision's HF LFS oid>"
//         }
//       ]
//     }
//   ]
// }
// Every shard requires a full local streaming SHA-256 and HF LFS comparison.
// This can take hours for huge quantizations. Safety limits reject work before
// hashing or spawning if the declared model sizes exceed the configured budget.
// Architecture+file checks alone cannot grant PASS: only an authentic response
// from the pinned, newly spawned llama-server does.
import { createHash, randomBytes } from "node:crypto";
import { spawn } from "node:child_process";
import {
  closeSync, createReadStream, existsSync, lstatSync, openSync, readFileSync,
  readSync, readdirSync, realpathSync, writeFileSync,
} from "node:fs";
import { createServer } from "node:net";
import { basename, dirname, isAbsolute, join, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";
import { setTimeout as delay } from "node:timers/promises";
import { matchesLfsReceipt, assertRepoIdentity, assertPrimaryArchitecture, loadPinnedArchitectures, needsPrimaryHeader, readGGUFArchitecture, GGUF_HEADER_LIMIT } from "./verify-curated-gguf.mjs";

const ROOT = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const CATALOG_PATH = join(ROOT, "src-tauri/resources/recommended-models.json");
const LOCK_PATH = join(ROOT, "src-tauri/resources/llama-runtime-lock.json");
const PUBLISHED_LOCK = JSON.parse(readFileSync(LOCK_PATH, "utf8"));
export const RUNTIME_COMMIT = PUBLISHED_LOCK.lanes.cuda.upstreamCommit;
export const RUNTIME_IDENTITY = PUBLISHED_LOCK.lanes.cuda.componentSha256;
const HEX_SHA = /^[a-f0-9]{64}$/i;
const REVISION = /^[a-f0-9]{40}$/i;
const REPO = /^[\w.-]+\/[\w.-]+$/;
const AUXILIARY =
  /(?:^|\/)(?:mmproj|mm-proj|mtp|dflash|draft|dspark|imatrix|tokenizer)(?:[-_.\/]|$)|(?:^|[-_.])(?:draft|tokenizer|imatrix)(?:[-_.]|$)/i;
const SHARD = /^(.*)-(\d+)-of-(\d+)\.gguf$/i;
const GIB = 1024 ** 3;
const MIN_WEIGHT_BYTES = 1024 * 1024;

export const DEFAULT_LIMITS = Object.freeze({
  maxModelGiB: 16,
  maxTotalHashGiB: 64,
  maxWallMinutes: 30,
  startupSeconds: 120,
  generationSeconds: 90,
  threads: 2,
  gpuLayers: 0,
  ctxSize: 2048,
  maxTokens: 128,
});
const RANGES = {
  maxModelGiB: [1, 8192], maxTotalHashGiB: [1, 65536],
  maxWallMinutes: [1, 1440], startupSeconds: [1, 1800],
  generationSeconds: [1, 600], threads: [1, 64],
  gpuLayers: [0, 999], ctxSize: [512, 8192], maxTokens: [16, 512],
};

function requireThat(value, message) {
  if (!value) throw new Error(message);
}

function absoluteFile(path, label) {
  requireThat(typeof path === "string" && isAbsolute(path)
    && resolve(path) === path, `${label}: canonical absolute path required`);
  requireThat(existsSync(path), `${label}: file does not exist: ${path}`);
  const state = lstatSync(path);
  requireThat(state.isFile() && !state.isSymbolicLink(), `${label}: not a regular file: ${path}`);
  // Reject junctions/symlinked parents; receipts must describe the exact
  // immutable physical bytes launched rather than a redirected path.
  const actual = realpathSync.native(path);
  requireThat(actual.toLowerCase() === path.toLowerCase(),
    `${label}: alias or linked parent path: ${path}`);
  return state;
}

export function normalizeLimits(overrides = {}) {
  requireThat(overrides && typeof overrides === "object" && !Array.isArray(overrides),
    "limits must be an object");
  for (const key of Object.keys(overrides)) {
    requireThat(Object.hasOwn(RANGES, key), `unknown resource limit ${key}`);
  }
  const limits = { ...DEFAULT_LIMITS, ...overrides };
  for (const [name, [min, max]] of Object.entries(RANGES)) {
    requireThat(Number.isSafeInteger(limits[name]) && limits[name] >= min && limits[name] <= max,
      `${name} must be an integer between ${min} and ${max}`);
  }
  return limits;
}

function validateRepoFilePath(path) {
  requireThat(typeof path === "string" && path.endsWith(".gguf")
    && !path.includes("\\") && !path.startsWith("/")
    && !path.split("/").some((segment) => segment === "" || segment === "." || segment === "..")
    && !AUXILIARY.test(path), `invalid/auxiliary HF GGUF path: ${JSON.stringify(path)}`);
}

export function validateModelReceipts(entry, pick) {
  requireThat(entry && entry.id === pick.id && entry.repo === pick.hf_repo,
    `${pick.hf_repo}: manifest model id/repo mismatch`);
  requireThat(REPO.test(entry.repo) && REVISION.test(entry.revision),
    `${entry.repo}: exact HF SHA revision (40 hex) required`);
  requireThat(typeof entry.firstShard === "string" && isAbsolute(entry.firstShard),
    `${entry.repo}: firstShard must be an absolute model path`);
  requireThat(Array.isArray(entry.files) && entry.files.length >= 1 && entry.files.length <= 1000,
    `${entry.repo}: complete file receipt array required`);

  const localPaths = new Set();
  const remotePaths = new Set();
  for (const [index, part] of entry.files.entries()) {
    requireThat(part && typeof part.path === "string" && isAbsolute(part.path)
      && resolve(part.path) === part.path,
    `${entry.repo}: file ${index} requires canonical absolute local path`);
    validateRepoFilePath(part.hfPath);
    requireThat(basename(part.path) === basename(part.hfPath),
      `${entry.repo}: local filename differs from HF shard filename`);
    requireThat(Number.isSafeInteger(part.bytes) && part.bytes >= MIN_WEIGHT_BYTES
      && HEX_SHA.test(part.sha256 ?? ""),
    `${entry.repo}: file ${index} lacks nontrivial byte count or SHA-256`);
    requireThat(!localPaths.has(part.path.toLowerCase()) && !remotePaths.has(part.hfPath),
      `${entry.repo}: duplicate shard receipt`);
    localPaths.add(part.path.toLowerCase());
    remotePaths.add(part.hfPath);
  }
  requireThat(entry.files[0].path === entry.firstShard,
    `${entry.repo}: firstShard must equal the first ordered receipt path`);
  const first = entry.files[0];
  const matcher = SHARD.exec(first.hfPath);
  if (!matcher) {
    requireThat(entry.files.length === 1, `${entry.repo}: standalone GGUF cannot have extra shards`);
  } else {
    const total = Number(matcher[3]);
    requireThat(Number(matcher[2]) === 1 && total >= 2 && total <= 1000
      && total === entry.files.length, `${entry.repo}: first shard must be 00001-of-N; complete N required`);
    for (const [i, part] of entry.files.entries()) {
      const item = SHARD.exec(part.hfPath);
      requireThat(item && item[1] === matcher[1] && Number(item[2]) === i + 1
        && Number(item[3]) === total && dirname(part.path) === dirname(first.path),
      `${entry.repo}: shard ${i + 1} is not the matching ordered set`);
    }
  }
  return {
    ...entry, files: entry.files.map((part) => ({ ...part })),
    bytes: entry.files.reduce((sum, part) => sum + part.bytes, 0),
  };
}

export function validateManifest(manifest, picks) {
  requireThat(Array.isArray(picks) && picks.length === 20 && new Set(picks.map((p) => p.hf_repo)).size === 20,
    "catalog must contain exactly 20 distinct curated picks");
  requireThat(manifest && manifest.schemaVersion === 1 && Array.isArray(manifest.models)
    && manifest.models.length === picks.length,
  "certification manifest must provide exact receipts for all 20 curated models");
  const models = manifest.models.map((entry, index) => validateModelReceipts(entry, picks[index]));
  requireThat(new Set(models.flatMap((m) => m.files.map((file) => file.path.toLowerCase()))).size
    === models.reduce((sum, model) => sum + model.files.length, 0),
  "different models reuse a local file path");
  return models;
}

export async function hashFile(path, deadlineMs = Infinity, signal) {
  const hash = createHash("sha256");
  for await (const chunk of createReadStream(path)) {
    requireThat(!signal?.aborted && Date.now() < deadlineMs,
      "interrupted/whole-run deadline exceeded during file hashing");
    hash.update(chunk);
  }
  return hash.digest("hex");
}

function ggufMagic(path) {
  const fd = openSync(path, "r");
  const bytes = Buffer.alloc(4);
  try {
    return readSync(fd, bytes, 0, 4, 0) === 4 && bytes.toString("ascii") === "GGUF";
  } finally {
    closeSync(fd);
  }
}

export async function verifyRuntime(runtimeRoot, lock, hashing = hashFile) {
  requireThat(typeof runtimeRoot === "string" && isAbsolute(runtimeRoot)
    && runtimeRoot === resolve(runtimeRoot), "runtime root must be canonical and absolute");
  requireThat(lock?.schemaVersion === 3 && lock.component === "llama-runtime"
    && lock.lanes?.cuda?.upstreamCommit === RUNTIME_COMMIT
    && lock.lanes?.cuda?.componentSha256 === RUNTIME_IDENTITY
    && lock.identityScheme === "artifact-v2"
    && Array.isArray(lock.lanes.cuda.files) && lock.lanes.cuda.files.length >= 8,
  "runtime lock is not the pinned published CUDA artifact");
  const listed = new Set();
  const rows = [];
  const runtimeFiles = [];
  for (const entry of lock.lanes.cuda.files) {
    requireThat(typeof entry.path === "string" && !entry.path.includes("\\")
      && !entry.path.startsWith("/") && !entry.path.split("/").some((x) => x === ".." || x === "")
      && !listed.has(entry.path) && HEX_SHA.test(entry.sha256 ?? "")
      && Number.isSafeInteger(entry.bytes) && entry.bytes > 0, "invalid runtime file lock");
    listed.add(entry.path);
    const path = join(runtimeRoot, ...entry.path.split("/"));
    const file = absoluteFile(path, "pinned runtime component");
    requireThat(file.size === entry.bytes, `wrong runtime DLL/file size: ${entry.path}`);
    const actual = await hashing(path);
    requireThat(actual === entry.sha256, `wrong runtime DLL/file SHA-256: ${entry.path}`);
    rows.push([entry.path, actual]);
    runtimeFiles.push({
      path: entry.path, bytes: entry.bytes, sha256: actual,
      stat: { size: file.size, ino: file.ino, mtimeMs: file.mtimeMs, ctimeMs: file.ctimeMs },
    });
  }
  rows.sort((a, b) => a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0);
  const composite = createHash("sha256");
  for (const [path, sha] of rows) composite.update(`${path}\n${sha}\n`);
  requireThat(composite.digest("hex") === RUNTIME_IDENTITY,
    "installed runtime composite identity differs from pinned published CUDA artifact");
  const binary = join(runtimeRoot, "llama", "cuda", "llama-server.exe");
  requireThat(listed.has("llama/cuda/llama-server.exe"),
    "locked runtime missing llama-server.exe");
  // Extra DLLs next to the launcher may be searched by the Windows loader,
  // making a perfect hash of the expected files insufficient to pin execution.
  for (const dirent of readdirSync(dirname(binary), { withFileTypes: true })) {
    requireThat(dirent.isFile() && listed.has(`llama/cuda/${dirent.name}`),
      `unexpected runtime binary or linked directory: ${dirent.name}`);
  }
  return {
    root: runtimeRoot, binary, binarySha256: runtimeFiles.find((f) => f.path.endsWith("/llama-server.exe")).sha256,
    identitySha256: RUNTIME_IDENTITY, upstreamCommit: RUNTIME_COMMIT, lane: "cuda",
    files: runtimeFiles,
  };
}

async function requestJson(url, init, timeoutMs, fetchImpl) {
  const controller = new AbortController();
  let timer;
  try {
    return await Promise.race([
      (async () => {
        const response = await fetchImpl(url, { ...init, signal: controller.signal });
        requireThat(response.ok, `HTTP ${response.status} at ${new URL(url).pathname}`);
        return response.json();
      })(),
      new Promise((_, reject) => {
        timer = setTimeout(() => { controller.abort(); reject(new Error("HTTP request timed out")); }, timeoutMs);
      }),
    ]);
  } finally {
    clearTimeout(timer);
  }
}

async function unusedPort() {
  const server = createServer();
  await new Promise((res, rej) => {
    server.once("error", rej);
    server.listen(0, "127.0.0.1", res);
  });
  const port = server.address().port;
  await new Promise((resolveClose) => server.close(resolveClose));
  return port;
}

export function launchArgs(firstShard, port, alias, apiKey, limits) {
  requireThat(isAbsolute(firstShard), "model path must be absolute");
  return [
    "--model", firstShard, "--host", "127.0.0.1", "--port", String(port),
    "--alias", alias, "--api-key", apiKey,
    "--ctx-size", String(limits.ctxSize), "--parallel", "1",
    "--threads", String(limits.threads), "--n-gpu-layers", String(limits.gpuLayers),
    "--fit", "off", "--no-warmup", "--no-ui", "--offline",
  ];
}

export function validateChatResponse(body, alias) {
  const choice = body?.choices?.[0];
  requireThat(body?.object === "chat.completion" && Array.isArray(body.choices)
    && body.choices.length === 1 && body.model === alias, "invalid or wrong-model chat completion");
  requireThat(choice.message?.role === "assistant" && typeof choice.message?.content === "string"
    && choice.message.content.trim().length > 0,
  "model did not generate visible assistant content");
  requireThat(choice.finish_reason === "stop", "model generation was truncated or did not stop normally");
  requireThat(Number.isSafeInteger(body.usage?.completion_tokens)
    && body.usage.completion_tokens > 0,
  "completion provides no evidence of decoded tokens");
  return {
    outputSha256: createHash("sha256").update(choice.message.content).digest("hex"),
    outputLength: choice.message.content.length,
    decodedTokens: body.usage.completion_tokens,
    finishReason: choice.finish_reason,
  };
}

export async function executeModel(binary, model, limits, {
  spawnImpl = spawn, fetchImpl = fetch, portImpl = unusedPort, sleepImpl = delay,
  signal, deadlineMs = Infinity,
} = {}) {
  requireThat(!signal?.aborted && Date.now() < deadlineMs,
    "certification deadline exceeded before server launch");
  const port = await portImpl();
  requireThat(Number.isInteger(port) && port >= 1 && port <= 65535, "invalid dedicated server port");
  const alias = `certify-${randomBytes(12).toString("hex")}`;
  const apiKey = randomBytes(24).toString("hex");
  const args = launchArgs(model.firstShard, port, alias, apiKey, limits);
  // Never shell through PATH; this is the exact SHA-verified absolute binary.
  const child = spawnImpl(binary, args, {
    cwd: dirname(binary), shell: false, windowsHide: true,
    stdio: ["ignore", "pipe", "pipe"],
    env: { ...process.env, LLAMA_ARG_MODEL_URL: "", LLAMA_ARG_HF_REPO: "" },
  });
  let closed = false;
  let exitDetails = "";
  let recentLogs = "";
  let cleanupFailed = false;
  const onOutput = (chunk) => {
    const safe = String(chunk).replaceAll(apiKey, "[redacted-key]");
    recentLogs = (recentLogs + safe).slice(-4096);
  };
  child.stdout?.on("data", onOutput);
  child.stderr?.on("data", onOutput);
  const closePromise = new Promise((done) => {
    child.once("error", (error) => {
      closed = true;
      exitDetails = error.message;
      done();
    });
    child.once("close", (code, signalCode) => {
      closed = true;
      exitDetails = `exit ${code}; signal ${signalCode}`;
      done();
    });
  });
  const base = `http://127.0.0.1:${port}`;
  const headers = { Authorization: `Bearer ${apiKey}` };
  try {
    const deadline = Math.min(deadlineMs, Date.now() + limits.startupSeconds * 1000);
    let healthy = false;
    while (Date.now() < deadline) {
      if (signal?.aborted) throw new Error("certification interrupted");
      if (closed) throw new Error(`llama-server exited before readiness: ${exitDetails} ${recentLogs.slice(-500)}`);
      try {
        const health = await requestJson(`${base}/health`, { headers },
          Math.min(2_000, Math.max(1, deadline - Date.now())), fetchImpl);
        if (health?.status === "ok") {
          healthy = true;
          break;
        }
      } catch { /* Not ready: repeat until strict startup deadline. */ }
      await sleepImpl(250);
    }
    requireThat(healthy, `llama-server /health not ready in ${limits.startupSeconds}s`);
    requireThat(!closed, `llama-server exited after health: ${exitDetails}`);
    requireThat(Date.now() < deadlineMs, "whole-run deadline exceeded after health");
    const inventory = await requestJson(`${base}/v1/models`, { headers },
      Math.min(5_000, Math.max(1, deadlineMs - Date.now())), fetchImpl);
    requireThat(Array.isArray(inventory?.data) && inventory.data.some((item) => item.id === alias),
      "the new server did not register the unique model alias");
    requireThat(!closed, `llama-server exited after inventory: ${exitDetails}`);
    const body = await requestJson(`${base}/v1/chat/completions`, {
      method: "POST",
      headers: { ...headers, "Content-Type": "application/json" },
      body: JSON.stringify({
        model: alias, stream: false, temperature: 0, max_tokens: limits.maxTokens,
        messages: [{ role: "user", content: "Reply with the word READY and nothing else." }],
      }),
    }, Math.min(limits.generationSeconds * 1000, Math.max(1, deadlineMs - Date.now())), fetchImpl);
    requireThat(!closed, `llama-server exited during generation: ${exitDetails}`);
    requireThat(!signal?.aborted && Date.now() < deadlineMs, "whole-run deadline exceeded during generation");
    return {
      ...validateChatResponse(body, alias),
      health: "ok", inventoryAliasVerified: true, pid: child.pid,
    };
  } catch (error) {
    throw new Error(`${error.message}; serverLogs=${recentLogs.slice(-800)}`);
  } finally {
    if (!closed) {
      child.kill("SIGKILL");
      const stopped = await Promise.race([
        closePromise.then(() => true),
        delay(5_000).then(() => false),
      ]);
      if (!stopped) cleanupFailed = true;
    }
    if (cleanupFailed) throw new Error("llama-server could not be confirmed terminated; stop before next model");
  }
}

async function hfModelEvidence(model, architectures, { fetchImpl = fetch, timeoutMs = 30_000, deadlineMs = Infinity } = {}) {
  const endpoint = `https://huggingface.co/api/models/${model.repo}`;
  const details = await requestJson(`${endpoint}/revision/${model.revision}`,
    {}, Math.min(timeoutMs, Math.max(1, deadlineMs - Date.now())), fetchImpl);
  assertRepoIdentity({ hf_repo: model.repo, hf_org: model.repo.split("/")[0] }, details);
  requireThat(details.sha === model.revision, `${model.repo}: HF revision is unavailable or mismatched`);
  // For projector/missing repository metadata, the exact local primary shard
  // is the source of architecture evidence; its full hash is verified below.
  let architectureModel = details;
  if (needsPrimaryHeader(details) || !architectures.has(details.gguf?.architecture)) {
    const fd = openSync(model.firstShard, "r");
    try {
      const bytes = Buffer.alloc(Math.min(model.files[0].bytes, GGUF_HEADER_LIMIT));
      const count = readSync(fd, bytes, 0, bytes.length, 0);
      architectureModel = { ...details, gguf: { architecture: readGGUFArchitecture(bytes.subarray(0, count)) } };
    } finally { closeSync(fd); }
  }
  const architecture = assertPrimaryArchitecture(architectureModel, architectures, model.repo);
  requireThat(Date.now() < deadlineMs, "whole-run deadline exceeded before HF tree");
  const tree = await requestJson(`${endpoint}/tree/${model.revision}?recursive=true&expand=false`,
    {}, Math.min(timeoutMs, Math.max(1, deadlineMs - Date.now())), fetchImpl);
  requireThat(Array.isArray(tree), `${model.repo}: HF revision file tree is invalid`);
  const nodes = new Map(tree.map((file) => [file.path, file]));
  for (const part of model.files) {
    const hf = nodes.get(part.hfPath);
    requireThat(matchesLfsReceipt(hf, part.bytes, part.sha256, details.gated !== false),
    `${model.repo}: revision LFS evidence mismatch for ${part.hfPath}`);
  }
  return { architecture, access: details.gated === false ? "public" : "authorization-required" };
}

export async function runCertification({
  manifest, catalog, runtimeRoot, lock, limits: requestedLimits = {},
  fetchImpl = fetch, spawnImpl = spawn, portImpl = unusedPort,
  hashing = hashFile, verifyRuntimeImpl = verifyRuntime, sleepImpl = delay,
  loadArchitecturesImpl = loadPinnedArchitectures,
  onProgress = () => {}, signal,
} = {}) {
  const started = new Date().toISOString();
  const report = {
    schemaVersion: 1, status: "FAIL", startedAt: started, completedAt: null,
    runtime: null, expectedRuntime: { upstreamCommit: RUNTIME_COMMIT, componentSha256: RUNTIME_IDENTITY },
    models: [], failures: [],
    caveats: [
      "This result applies only to the exact tested executable, its DLL bundle, the listed HF revisions and local GGUF bytes.",
      "One short text response does not prove tool calling, multimodal inference, long-context correctness, or cross-hardware compatibility.",
      "No model files are downloaded. Every model part must already exist, match its SHA-256, and be backed by the exact Hugging Face revision.",
      "Do not mutate or replace the GGUF files or runtime DLL directory during certification. Metadata snapshots detect ordinary changes, not adversarial concurrent replacement.",
    ],
  };
  const fail = (error) => {
    report.failures.push(error instanceof Error ? error.message : String(error));
    report.completedAt = new Date().toISOString();
    onProgress(report);
    return report;
  };
  let models, limits;
  try {
    limits = normalizeLimits(requestedLimits);
    report.limits = limits;
    models = validateManifest(manifest, catalog);
    report.models = models.map((m) => ({
      id: m.id, repo: m.repo, revision: m.revision, firstShard: m.firstShard,
      modelBytes: m.bytes, status: "NOT_RUN", evidence: null, error: null,
      // These are user-supplied claims until their HF revision/tree and local
      // bytes are checked; never mistake them for verified evidence.
      declaredReceipts: m.files.map(({ path, hfPath, bytes, sha256 }) => ({
        path, hfPath, bytes, sha256,
      })),
    }));
    const sum = models.reduce((total, m) => total + m.bytes, 0);
    requireThat(models.every((m) => m.bytes <= limits.maxModelGiB * GIB),
      `model exceeds configured maxModelGiB=${limits.maxModelGiB}; no hashing/loading started`);
    requireThat(sum <= limits.maxTotalHashGiB * GIB,
      `all model receipts exceed maxTotalHashGiB=${limits.maxTotalHashGiB}; no hashing/loading started`);
    for (const model of models) {
      for (const part of model.files) {
        const file = absoluteFile(part.path, `${model.repo} model shard`);
        requireThat(file.size === part.bytes, `${model.repo} model shard size mismatch: ${part.path}`);
      }
    }
    const wallDeadline = Date.now() + limits.maxWallMinutes * 60_000;
    const boundedHash = (path) => hashing(path, wallDeadline, signal);
    report.runtime = await verifyRuntimeImpl(runtimeRoot, lock, boundedHash);
    requireThat(report.runtime?.upstreamCommit === RUNTIME_COMMIT
      && report.runtime?.identitySha256 === RUNTIME_IDENTITY
      && isAbsolute(report.runtime?.binary ?? "")
      && HEX_SHA.test(report.runtime?.binarySha256 ?? ""),
    "installed llama-server runtime does not match pinned CUDA identity");
    // Certification executes the exact CUDA artifact, not the other four lanes.
    const architectures = await loadArchitecturesImpl(fetchImpl, lock, ["cuda"]);
    requireThat(architectures instanceof Set && architectures.size > 0, "pinned CUDA architecture source is empty");
    onProgress(report);
    for (const [i, model] of models.entries()) {
      const result = report.models[i];
      result.status = "FAIL";
      try {
        requireThat(!signal?.aborted && Date.now() < wallDeadline, "whole-run deadline exceeded/interrupted");
        const metadata = await hfModelEvidence(model, architectures, { fetchImpl, deadlineMs: wallDeadline });
        const files = [];
        const before = model.files.map((part) => {
          const stat = absoluteFile(part.path, "pre-hash model shard");
          requireThat(ggufMagic(part.path), `${model.repo}: invalid GGUF magic: ${part.path}`);
          return { size: stat.size, mtimeMs: stat.mtimeMs, ctimeMs: stat.ctimeMs, ino: stat.ino };
        });
        for (const part of model.files) {
          requireThat(!signal?.aborted && Date.now() < wallDeadline,
            "whole-run deadline exceeded during integrity verification");
          const digest = await boundedHash(part.path);
          requireThat(digest.toLowerCase() === part.sha256.toLowerCase(),
            `${model.repo}: local GGUF SHA-256 mismatch: ${part.path}`);
          files.push({ path: part.path, hfPath: part.hfPath, bytes: part.bytes, sha256: digest });
        }
        // Repeat stat evidence after hashing, immediately before spawning.
        // This cannot fully prevent concurrent writes or a forged mtime;
        // the operator must keep the model directory quiescent.
        for (const [index, part] of model.files.entries()) {
          const stat = absoluteFile(part.path, "pre-launch model shard");
          const previous = before[index];
          requireThat(stat.size === previous.size && stat.mtimeMs === previous.mtimeMs
            && stat.ctimeMs === previous.ctimeMs && stat.ino === previous.ino,
          `${model.repo}: GGUF shard changed during integrity verification`);
        }
        for (const runtimeFile of report.runtime.files ?? []) {
          const now = absoluteFile(join(report.runtime.root, ...runtimeFile.path.split("/")),
            "pre-launch pinned runtime file");
          const previous = runtimeFile.stat;
          requireThat(previous && now.size === previous.size && now.ino === previous.ino
            && now.mtimeMs === previous.mtimeMs && now.ctimeMs === previous.ctimeMs,
          `${model.repo}: pinned runtime changed after hashing: ${runtimeFile.path}`);
        }
        const inference = await executeModel(report.runtime.binary, model, limits, {
          fetchImpl, spawnImpl, portImpl, sleepImpl, signal, deadlineMs: wallDeadline,
        });
        result.status = "PASS";
        result.evidence = { ...metadata, files, inference };
        onProgress(report);
      } catch (error) {
        result.error = error instanceof Error ? error.message : String(error);
        return fail(`${model.repo}: ${result.error}`);
      }
    }
    report.status = "PASS";
    report.completedAt = new Date().toISOString();
    onProgress(report);
    return report;
  } catch (error) {
    return fail(error);
  }
}

function usage() {
  return [
    "bun scripts/certify-curated-inference.mjs --manifest <absolute JSON> --runtime-root <absolute installed component> --report <absolute NEW JSON>",
    "Options: --max-model-gib 16 --max-total-hash-gib 64 --max-wall-minutes 30",
    "         --startup-seconds 120 --generation-seconds 90 --threads 2 --gpu-layers 0 --ctx-size 2048 --max-tokens 128",
    "All 20 models required. No downloads. Missing files/unverified runtime/timeout = FAIL; no partial PASS.",
  ].join("\n");
}

export function parseCli(args) {
  if (args.length === 1 && args[0] === "--help") return { help: true };
  const map = {
    "--manifest": "manifestPath", "--runtime-root": "runtimeRoot", "--report": "reportPath",
    "--max-model-gib": "maxModelGiB", "--max-total-hash-gib": "maxTotalHashGiB",
    "--max-wall-minutes": "maxWallMinutes", "--startup-seconds": "startupSeconds",
    "--generation-seconds": "generationSeconds", "--threads": "threads",
    "--gpu-layers": "gpuLayers", "--ctx-size": "ctxSize", "--max-tokens": "maxTokens",
  };
  const options = {}, limits = {};
  for (let i = 0; i < args.length; i += 2) {
    const flag = args[i], name = map[flag];
    requireThat(name && args[i + 1] && !args[i + 1].startsWith("--")
      && !Object.hasOwn(options, name) && !Object.hasOwn(limits, name),
    `unknown, duplicated or valueless CLI flag: ${flag}`);
    if (Object.hasOwn(RANGES, name)) {
      requireThat(/^\d+$/.test(args[i + 1]), `invalid integer for ${flag}`);
      limits[name] = Number(args[i + 1]);
    } else options[name] = args[i + 1];
  }
  for (const name of ["manifestPath", "runtimeRoot", "reportPath"]) {
    requireThat(typeof options[name] === "string" && isAbsolute(options[name])
      && resolve(options[name]) === options[name], `${name} must be a canonical absolute path`);
  }
  requireThat(!existsSync(options.reportPath), "refusing to overwrite existing certification report");
  return { ...options, limits: normalizeLimits(limits) };
}

if (import.meta.main) {
  let options;
  try {
    options = parseCli(process.argv.slice(2));
    if (options.help) {
      console.log(usage());
    } else {
      // Create the report BEFORE trying to read any models or runtime files.
      // Even an unreadable manifest becomes a machine-readable FAIL artifact.
      const persist = (value, newFile = false) => {
        writeFileSync(options.reportPath, JSON.stringify(value, null, 2) + "\n",
          { encoding: "utf8", flag: newFile ? "wx" : "w" });
      };
      persist({
        schemaVersion: 1, status: "FAIL",
        failures: ["certification interrupted before completing"], models: [],
      }, true);
      try {
        const manifest = JSON.parse(readFileSync(options.manifestPath, "utf8"));
        const catalog = JSON.parse(readFileSync(CATALOG_PATH, "utf8"));
        const lock = JSON.parse(readFileSync(LOCK_PATH, "utf8"));
        const aborter = new AbortController();
        for (const signal of ["SIGINT", "SIGTERM"]) {
          process.on(signal, () => aborter.abort());
        }
        const report = await runCertification({
          manifest, catalog, lock, runtimeRoot: options.runtimeRoot,
          limits: options.limits, onProgress: persist, signal: aborter.signal,
        });
        persist(report);
        console.log(`${report.status} certified ${report.models?.filter((m) => m.status === "PASS").length ?? 0}/15 with real llama-server; report: ${options.reportPath}`);
        for (const issue of report.failures) console.error(issue);
        if (report.status !== "PASS") process.exitCode = 1;
      } catch (error) {
        persist({
          schemaVersion: 1, status: "FAIL", completedAt: new Date().toISOString(),
          expectedRuntime: { upstreamCommit: RUNTIME_COMMIT, componentSha256: RUNTIME_IDENTITY },
          failures: [error.message], models: [],
        });
        console.error(`FAIL before certification: ${error.message}; report: ${options.reportPath}`);
        process.exitCode = 1;
      }
    }
  } catch (error) {
    console.error(error.message);
    console.error(usage());
    process.exitCode = 2;
  }
}
