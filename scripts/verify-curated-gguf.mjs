// Live release preflight for the 20 MCC Explorer "Our Picks".
//
// Checks:
//   1. Hugging Face repo exists, is public (open or gated), and exposes
//      an actual GGUF architecture supported by pinned llama.cpp.
//      Gated downloads require the user to obtain access through Explorer.
//   2. A recursive HF tree contains real LFS-backed model weights, either a
//      standalone GGUF or every part of a complete numbered shard set.
// Auxiliary projectors, MTP heads, draft models, imatrix and tokenizers do not
// count as runnable model weights.
//
// A recognized architecture is only the first prerequisite for running a
// model. Tensor compatibility, available memory, model load, generation,
// tool-calling and multimodal use are NOT proven by this metadata preflight.
//
// Run: bun scripts/verify-curated-gguf.mjs
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { LOCK as publishedLock, LANES, validateRuntimeLock } from "./verify-published-llama-runtime.mjs";

const catalogPath = resolve(import.meta.dir, "../src-tauri/resources/recommended-models.json");
export const RUNTIME_SOURCE_COMMIT = publishedLock.lanes.cuda.upstreamCommit;
// SHA-256 of the upstream source *at that exact commit*. The compiled
// experimental runtime may have local patches; this is an architecture-table
// upper bound, not a binary-load test. Revise only with an explicit runtime
// update and independent verification.
export const ARCH_SOURCE_SHA256 = publishedLock.lanes.cuda.sourceArchitectureSha256;
export const ARCH_SOURCE_URL =
  `https://raw.githubusercontent.com/ggml-org/llama.cpp/${RUNTIME_SOURCE_COMMIT}/src/llama-arch.cpp`;
// Architecture recognition comes only from the hash-verified runtime source.
// These are known non-primary-chat roles, not a second list of supported LLMs.
// The source table also contains encoders, projector, draft and speech models.
const NON_CHAT_ARCHITECTURES = new Set([
  "clip", "bert", "modern-bert", "nomic-bert", "nomic-bert-moe", "neo-bert",
  "jina-bert-v2", "jina-bert-v3", "eurobert", "t5encoder", "gemma-embedding",
  "gemma-embedding2", "llama-embed", "pangu-embedded", "gemma4-assistant",
  "eagle3", "dflash", "wavtokenizer-dec", "qwen3tts", "pockettts", "moshi",
  "zonos3", "kokoro", "tiny-voca", "deepseek2-ocr", "paddleocr",
]);
const NON_CHAT_PIPELINES = new Set([
  "feature-extraction", "sentence-similarity", "text-classification", "token-classification",
  "fill-mask", "text-to-speech", "text-to-audio", "automatic-speech-recognition",
  "audio-classification", "image-classification", "image-feature-extraction",
  "object-detection", "image-segmentation", "text-to-image",
]);
const HF_API = "https://huggingface.co/api/models/";
const SHARD = /^(.*)-(\d+)-of-(\d+)\.gguf$/i;
// Deliberately includes directory segments: a model inside an 'MTP/' or
// 'draft/' directory must never be mistaken for a primary language model.
const AUXILIARY =
  /(?:^|\/)(?:mmproj|mm-proj|mtp|dflash|draft|dspark|imatrix|tokenizer)(?:[-_.\/]|$)|(?:^|[-_.])(?:draft|tokenizer|imatrix)(?:[-_.]|$)/i;
const MIN_GGUF_BYTES = 1024 * 1024;

function assert(condition, message) {
  if (!condition) throw new Error(message);
}

async function jsonResponse(url, fetchImpl) {
  const response = await fetchImpl(url, {
    headers: { "User-Agent": "CodeDweller-Release-Catalog-Verification" },
    signal: AbortSignal.timeout(30_000),
  });
  if (!response.ok) {
    throw new Error(`${url}: HTTP ${response.status}`);
  }
  return response.json();
}

// The complete supported-architecture set is read from the locked upstream
// source, after checking its content hash. A model name appearing on a README
// or a generic llama.cpp architecture elsewhere does not grant support here.
export function parsePinnedArchitectures(source, pin = publishedLock.lanes.cuda) {
  assert(typeof source === "string", "llama.cpp architecture source is missing");
  const actual = createHash("sha256").update(source, "utf8").digest("hex");
  assert(actual === pin.sourceArchitectureSha256,
    `llama.cpp architecture source hash mismatch: expected ${pin.sourceArchitectureSha256}, got ${actual}`);
  const architectures = new Set();
  for (const match of source.matchAll(/^\s*\{\s*LLM_ARCH_[A-Z0-9_]+,\s*"([a-z0-9_-]+)"\s*\},/gm)) {
    assert(!architectures.has(match[1]), `llama.cpp duplicate architecture ${match[1]}`);
    architectures.add(match[1]);
  }
  assert(architectures.size === pin.sourceArchitectureCount,
    `pinned llama.cpp source must define ${pin.sourceArchitectureCount} architectures; found ${architectures.size}`);
  return architectures;
}

export async function loadPinnedArchitectureMap(fetchImpl = fetch, lock = publishedLock, lanes = LANES) {
  validateRuntimeLock(lock);
  assert(Array.isArray(lanes) && lanes.length > 0 && lanes.every((lane) => LANES.includes(lane)),
    "invalid architecture source lanes");
  const sources = new Map();
  const result = new Map();
  for (const lane of lanes) {
    const pin = lock.lanes[lane];
    if (!sources.has(pin.upstreamCommit)) {
      const url = `https://raw.githubusercontent.com/ggml-org/llama.cpp/${pin.upstreamCommit}/src/llama-arch.cpp`;
      const response = await fetchImpl(url, {
        headers: { "User-Agent": "CodeDweller-Release-Catalog-Verification" },
        signal: AbortSignal.timeout(30_000),
      });
      assert(response.ok, `cannot load pinned llama.cpp source: HTTP ${response.status}`);
      sources.set(pin.upstreamCommit, await response.text());
    }
    const architectures = parsePinnedArchitectures(sources.get(pin.upstreamCommit), pin);
    result.set(lane, architectures);
  }
  return result;
}

export async function loadPinnedArchitectures(fetchImpl = fetch, lock = publishedLock, lanes = LANES) {
  const map = await loadPinnedArchitectureMap(fetchImpl, lock, lanes);
  const sets = [...map.values()];
  return new Set([...sets[0]].filter((arch) => sets.every((set) => set.has(arch))));
}

// Keep per-lane architecture reporting, but require one upstream revision for all lanes.
// Source recognition is not proof of model execution on a particular backend.
export async function loadCatalogArchitectures(fetchImpl = fetch, lock = publishedLock) {
  return loadPinnedArchitectureMap(fetchImpl, lock);
}

// Explicit preview only: source recognition for a not-yet-published candidate.
// This does not alter the release lock or certify a compiled runtime artifact.
export async function loadCandidateArchitectures(commit, sha256, count, fetchImpl = fetch) {
  assert(/^[a-f0-9]{40}$/.test(commit ?? "") && /^[a-f0-9]{64}$/.test(sha256 ?? "")
    && Number.isSafeInteger(count) && count > 0, "invalid candidate source pin");
  const response = await fetchImpl(`https://raw.githubusercontent.com/ggml-org/llama.cpp/${commit}/src/llama-arch.cpp`, {
    signal: AbortSignal.timeout(30_000), headers: { "User-Agent": "CodeDweller-Release-Catalog-Verification" },
  });
  assert(response.ok, `cannot load candidate llama.cpp source: HTTP ${response.status}`);
  return new Map([[`candidate:${commit.slice(0, 12)}`, parsePinnedArchitectures(await response.text(), {
    sourceArchitectureSha256: sha256, sourceArchitectureCount: count,
  })]]);
}

// The model API's `gguf.architecture` is derived from GGUF metadata. Filename
// suffix, model family label or Transformers config are not a substitute.
export function assertRepoIdentity(pick, model) {
  const repo = pick?.hf_repo;
  assert(typeof repo === "string" && /^[\w.-]+\/[\w.-]+$/.test(repo)
    && pick.hf_org === repo.split("/")[0], `invalid curated HF repo ${JSON.stringify(repo)}`);
  assert(model && typeof model === "object" && model.id === repo,
    `${repo}: HF model metadata does not identify this exact repository`);
  assert(model.private === false, `${repo}: HF repository is private or privacy state unknown`);
  assert(model.gated === false || model.gated === true || model.gated === "auto" || model.gated === "manual",
    `${repo}: unknown HF gating state`);
  return repo;
}

export function assertRepoCompatibility(pick, model, architectures) {
  return assertPrimaryArchitecture(model, architectures, assertRepoIdentity(pick, model));
}

// Shared by metadata preflight and actual inference certification. A recognized
// architecture is necessary, not sufficient; the GGUF weight set and real
// generation checks still apply. Do not infer support from filenames or aliases.
export function assertPrimaryArchitecture(model, architectures, repo) {
  const arch = model?.gguf?.architecture;
  assert(typeof arch === "string" && arch.length > 0,
    `${repo}: HF model metadata is missing GGUF general.architecture`);
  assert(architectures instanceof Map ? [...architectures.values()].some((set) => set.has(arch))
    : architectures instanceof Set && architectures.has(arch),
    `${repo}: GGUF architecture ${JSON.stringify(arch)} unsupported by pinned llama.cpp runtime lanes`);
  assert(!NON_CHAT_ARCHITECTURES.has(arch) && !NON_CHAT_PIPELINES.has(model.pipeline_tag),
    `${repo}: GGUF architecture ${JSON.stringify(arch)} or pipeline is not a primary chat language model`);
  return arch;
}

// A repo can advertise its projector architecture. Read the actual first
// primary weight shard instead of inventing a repository-specific override.
export const GGUF_HEADER_LIMIT = 1024 * 1024;
export function needsPrimaryHeader(model) {
  return !model?.gguf?.architecture || NON_CHAT_ARCHITECTURES.has(model.gguf.architecture);
}
export function readGGUFArchitecture(bytes) {
  const data = Buffer.from(bytes);
  let offset = 0, big = false;
  function take(n) {
    assert(Number.isSafeInteger(n) && n >= 0 && n <= data.length - offset, "truncated/bounded GGUF header");
    const start = offset; offset += n; return start;
  }
  function u32() { const at = take(4); return big ? data.readUInt32BE(at) : data.readUInt32LE(at); }
  function u64() {
    const at = take(8), value = big ? data.readBigUInt64BE(at) : data.readBigUInt64LE(at);
    assert(value <= BigInt(Number.MAX_SAFE_INTEGER), "invalid GGUF metadata length");
    return Number(value);
  }
  function string() { const n = u64(); const at = take(n); return data.toString("utf8", at, at + n); }
  assert(data.toString("ascii", take(4), 4) === "GGUF", "invalid GGUF header magic");
  const version = u32();
  if (version === 0x02000000 || version === 0x03000000) big = true;
  else assert(version === 2 || version === 3, "unsupported GGUF header version");
  assert(u64() > 0, "GGUF has no tensors");
  const count = u64();
  assert(count <= 1000000, "invalid GGUF metadata count");
  const widths = [1, 1, 2, 2, 4, 4, 4, 1, 0, 0, 8, 8, 8];
  function skip(type, depth = 0) {
    assert(depth <= 2 && type >= 0 && type < widths.length, "unsupported GGUF metadata type");
    if (widths[type]) { take(widths[type]); return; }
    if (type === 8) { take(u64()); return; }
    const element = u32(), n = u64();
    assert(element < widths.length && element !== 9, "invalid GGUF array type");
    if (widths[element]) { take(n * widths[element]); return; }
    assert(n <= Math.floor((data.length - offset) / 8), "truncated/bounded GGUF array");
    for (let i = 0; i < n; i++) skip(element, depth + 1);
  }
  for (let i = 0; i < count; i++) {
    const key = string(), type = u32();
    if (key === "general.architecture") {
      assert(type === 8, "invalid GGUF architecture metadata type");
      const arch = string();
      assert(/^[a-z0-9_-]+$/.test(arch), "invalid GGUF architecture metadata value");
      return arch;
    }
    skip(type);
  }
  throw new Error("GGUF header missing general.architecture");
}

async function remotePrimaryArchitecture(repo, revision, part, fetchImpl) {
  assert(/^[a-f0-9]{40}$/.test(revision ?? ""), `${repo}: missing immutable HF revision for GGUF header`);
  const path = part.path.split("/");
  assert(path.every((piece) => piece && piece !== "." && piece !== ".." && !piece.includes("\\")), "invalid primary GGUF path");
  const length = Math.min(part.size, GGUF_HEADER_LIMIT);
  const response = await fetchImpl(`https://huggingface.co/${repo}/resolve/${revision}/${path.map(encodeURIComponent).join("/")}`, {
    headers: { Range: `bytes=0-${length - 1}`, "Accept-Encoding": "identity" }, signal: AbortSignal.timeout(30_000),
  });
  const range = `bytes 0-${length - 1}/${part.size}`;
  if (response.status !== 206 || response.headers.get("Content-Range") !== range) {
    await response.body?.cancel();
    throw new Error(`${repo}: server did not honor bounded primary GGUF header range`);
  }
  const reader = response.body?.getReader();
  assert(reader, `${repo}: missing GGUF header response body`);
  const chunks = []; let total = 0;
  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) break;
      total += value.byteLength;
      assert(total <= length, "GGUF header response exceeded requested range");
      chunks.push(Buffer.from(value));
    }
  } finally { await reader.cancel(); }
  assert(total === length, "incomplete GGUF header range response");
  return readGGUFArchitecture(Buffer.concat(chunks, total));
}

// The public Hub tree masks LFS object IDs for gated repositories. The
// revision-pinned Git blob ID, LFS size and pointer size remain public.
// This is listing evidence only, not proof of download access or file bytes.
export function hasRedactedLfsPointer(file) {
  return typeof file?.lfs?.oid === "string" && /^\*{64}$/.test(file.lfs.oid)
    && typeof file.oid === "string" && /^[a-f0-9]{40}$/i.test(file.oid)
    && Number.isSafeInteger(file.lfs.size) && file.lfs.size > 0
    && Number.isSafeInteger(file.lfs.pointerSize) && file.lfs.pointerSize > 0
    && file.lfs.pointerSize < 1024;
}

// Reconstruct the canonical Git LFS pointer from an exact receipt and verify
// its Git blob identity. A masked hash is never accepted as a digest.
export function matchesLfsReceipt(file, bytes, sha256, gated = false) {
  if (file?.type !== "file" || file.size !== bytes || file.lfs?.size !== bytes
    || !/^[a-f0-9]{64}$/i.test(sha256 ?? "")) return false;
  if (typeof file.lfs.oid === "string" && /^[a-f0-9]{64}$/i.test(file.lfs.oid)) {
    return file.lfs.oid.toLowerCase() === sha256.toLowerCase();
  }
  if (!gated || !hasRedactedLfsPointer(file)) return false;
  const pointer = Buffer.from(`version https://git-lfs.github.com/spec/v1\noid sha256:${sha256.toLowerCase()}\nsize ${bytes}\n`);
  if (pointer.length !== file.lfs.pointerSize) return false;
  return createHash("sha1").update(`blob ${pointer.length}\0`).update(pointer).digest("hex") === file.oid.toLowerCase();
}

function validWeightFile(file, gated = false) {
  if (file?.type !== "file" || typeof file.path !== "string"
    || !file.path.toLowerCase().endsWith(".gguf") || AUXILIARY.test(file.path)) return false;
  const bytes = file.lfs?.size ?? file.size;
  // Require LFS metadata, not a filename alone. Redacted pointers count only
  // for repositories explicitly identified by the Hub as gated.
  return Number.isSafeInteger(bytes) && bytes >= MIN_GGUF_BYTES
    && Number.isSafeInteger(file.size) && file.size === bytes
    && ((typeof file.lfs?.oid === "string" && /^[a-f0-9]{64}$/i.test(file.lfs.oid))
      || (gated && hasRedactedLfsPointer(file)));
}

export function findCompleteWeightSets(tree, gated = false) {
  if (!Array.isArray(tree)) return [];
  const standalone = [];
  const sharded = new Map();
  for (const file of tree) {
    if (!validWeightFile(file, gated)) continue;
    const match = SHARD.exec(file.path);
    if (!match) {
      standalone.push({ parts: [file.path], sizeBytes: file.size });
      continue;
    }
    const part = Number(match[2]);
    const total = Number(match[3]);
    if (!Number.isSafeInteger(part) || !Number.isSafeInteger(total)
      || part < 1 || total < 2 || total > 1000 || part > total) continue;
    const key = `${match[1].toLowerCase()}/${total}`;
    const group = sharded.get(key) ?? { total, parts: new Map() };
    // Duplicates may be malformed aliases or ambiguous tree entries. Fail the
    // group rather than silently counting one of them as a valid shard.
    if (group.parts.has(part)) group.duplicate = true;
    group.parts.set(part, file);
    sharded.set(key, group);
  }
  const complete = [...standalone];
  for (const { total, parts, duplicate } of sharded.values()) {
    if (duplicate || parts.size !== total) continue;
    if (!Array.from({ length: total }, (_, index) => index + 1).every((part) => parts.has(part))) continue;
    const ordered = Array.from({ length: total }, (_, index) => parts.get(index + 1));
    complete.push({
      parts: ordered.map((file) => file.path),
      sizeBytes: ordered.reduce((sum, file) => sum + file.size, 0),
    });
  }
  return complete;
}

export async function verifyPick(pick, architectures, fetchImpl = fetch) {
  const repo = pick?.hf_repo;
  assert(typeof repo === "string" && /^[\w.-]+\/[\w.-]+$/.test(repo)
    && pick.hf_org === repo.split("/")[0], `invalid curated HF repo ${JSON.stringify(repo)}`);
  const model = await jsonResponse(`${HF_API}${repo}`, fetchImpl);
  assertRepoIdentity(pick, model);
  const fallback = needsPrimaryHeader(model);
  let architecture = fallback ? null : assertPrimaryArchitecture(model, architectures, repo);
  const revision = /^[a-f0-9]{40}$/.test(model.sha ?? "") ? model.sha : "main";
  assert(model.gated === false || revision !== "main", `${repo}: missing immutable gated repository revision`);
  const tree = await jsonResponse(`${HF_API}${repo}/tree/${revision}?recursive=true&expand=false`, fetchImpl);
  const gated = model.gated !== false;
  const weightSets = findCompleteWeightSets(tree, gated);
  assert(weightSets.length > 0,
    `${repo}: no real LFS-backed standalone GGUF weights or complete numbered model-weight shard set`);
  if (fallback) {
    const primary = [...weightSets].sort((a, b) => a.sizeBytes - b.sizeBytes)[0].parts[0];
    const part = tree.find((node) => node.path === primary && validWeightFile(node, gated));
    const actual = await remotePrimaryArchitecture(repo, model.sha, part, fetchImpl);
    architecture = assertPrimaryArchitecture({ ...model, gguf: { architecture: actual } }, architectures, repo);
  }
  const result = { repo, architecture, weightSets: weightSets.length, access: model.gated === false ? "public" : "authorization-required" };
  if (architectures instanceof Map) result.supportedLanes = [...architectures].filter(([, set]) => set.has(architecture)).map(([lane]) => lane);
  return result;
}

export async function verifyCatalog(picks, architectures, fetchImpl = fetch, output = console) {
  assert(Array.isArray(picks) && picks.length === 20,
    "Expected exactly 20 bundled MCC Explorer recommendations");
  assert(new Set(picks.map((pick) => pick?.hf_repo)).size === 20,
    "MCC curated repositories must be distinct");
  const failures = [];
  const results = [];
  for (let i = 0; i < picks.length; i += 3) {
    const batch = await Promise.allSettled(picks.slice(i, i + 3)
      .map((pick) => verifyPick(pick, architectures, fetchImpl)));
    for (let j = 0; j < batch.length; j++) {
      const status = batch[j];
      if (status.status === "fulfilled") {
        results.push(status.value);
        output.log(`PASS ${String(i + j + 1).padStart(2)} ${status.value.repo} (${status.value.architecture}, ${status.value.weightSets} GGUF weight set(s); ${status.value.access}${status.value.supportedLanes ? `; recognized by ${status.value.supportedLanes.join(", ")}` : ""})`);
      } else {
        const message = `${picks[i + j]?.hf_repo}: ${status.reason?.message ?? status.reason}`;
        failures.push(message);
        output.error(`FAIL ${String(i + j + 1).padStart(2)} ${message}`);
      }
    }
  }
  assert(failures.length === 0,
    `MCC GGUF catalog failed ${failures.length}/${picks.length} strict runtime preflight checks`);
  output.log(`Verified ${results.length}/${picks.length} public HF GGUF repositories (including gated repositories requiring user authorization) have complete weight sets and architectures recognized by at least one checked llama.cpp source (see per-model lane results). Gated download authorization and redacted LFS digests are NOT verified here. Full model load, generation, tools and multimodal compatibility remain UNVERIFIED.`);
  return results;
}

if (import.meta.main) {
  const picks = JSON.parse(readFileSync(catalogPath, "utf8"));
  const args = process.argv.slice(2);
  assert(args.length === 0 || (args.length === 4 && args[0] === "--candidate-source"),
    "usage: verify-curated-gguf.mjs [--candidate-source <commit> <architecture-sha256> <architecture-count>]");
  if (args.length) console.log("CANDIDATE SOURCE PREVIEW ONLY ? not published runtime or binary certification");
  const architectures = args.length ? await loadCandidateArchitectures(args[1], args[2], Number(args[3])) : await loadCatalogArchitectures();
  await verifyCatalog(picks, architectures);
}
