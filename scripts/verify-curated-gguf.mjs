// Live release preflight for the 15 MCC Explorer "Our Picks".
//
// Checks:
//   1. Hugging Face repo exists, is ungated for unauthenticated downloads,
//      and exposes an actual GGUF architecture supported by pinned llama.cpp.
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

const catalogPath = resolve(import.meta.dir, "../src-tauri/resources/recommended-models.json");
const publishedLock = JSON.parse(readFileSync(
  resolve(import.meta.dir, "../src-tauri/resources/llama-runtime-v080-lock.json"), "utf8",
));
export const RUNTIME_SOURCE_COMMIT = publishedLock.upstreamCommit;
// SHA-256 of the upstream source *at that exact commit*. The compiled
// experimental runtime may have local patches; this is an architecture-table
// upper bound, not a binary-load test. Revise only with an explicit runtime
// update and independent verification.
export const ARCH_SOURCE_SHA256 = publishedLock.sourceArchitectureSha256;
export const ARCH_SOURCE_URL =
  `https://raw.githubusercontent.com/ggml-org/llama.cpp/${RUNTIME_SOURCE_COMMIT}/src/llama-arch.cpp`;
// Architectures actually used by the reviewed curated language-model entries.
// The llama-arch.cpp lookup table also includes CLIP (explicitly "dummy, only
// used by llama-quantize") and embedding/encoder architectures. A future pick
// cannot silently gain release eligibility solely because its enum name
// appears in that table: extend this set only after model-specific review.
export const CURATED_LLM_ARCHITECTURES = new Set([
  "deepseek4", "gemma4", "glm-dsa", "glm5-next", "kimi-k3",
  "mimo2", "nemotron_h_moe", "qwen35", "qwen35moe", "qwen4exp",
]);
const HF_API = "https://huggingface.co/api/models/";
const SHARD = /^(.*)-(\d+)-of-(\d+)\.gguf$/i;
// Deliberately includes directory segments: a model inside an 'MTP/' or
// 'draft/' directory must never be mistaken for a primary language model.
const AUXILIARY =
  /(?:^|\/)(?:mmproj|mm-proj|mtp|dflash|draft|dspark|imatrix|tokenizer)(?:[-_.\/]|$)|(?:^|[-_.])(?:draft|tokenizer)(?:[-_.]|$)/i;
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
export function parsePinnedArchitectures(source) {
  assert(typeof source === "string", "llama.cpp architecture source is missing");
  const actual = createHash("sha256").update(source, "utf8").digest("hex");
  assert(actual === ARCH_SOURCE_SHA256,
    `llama.cpp architecture source hash mismatch: expected ${ARCH_SOURCE_SHA256}, got ${actual}`);
  const architectures = new Set();
  for (const match of source.matchAll(/^\s*\{\s*LLM_ARCH_[A-Z0-9_]+,\s*"([a-z0-9_-]+)"\s*\},/gm)) {
    assert(!architectures.has(match[1]), `llama.cpp duplicate architecture ${match[1]}`);
    architectures.add(match[1]);
  }
  assert(architectures.size === publishedLock.sourceArchitectureCount,
    `pinned llama.cpp source must define ${publishedLock.sourceArchitectureCount} architectures; found ${architectures.size}`);
  assert(architectures.has("glm5-next") && architectures.has("deepseek4")
    && architectures.has("kimi-k3") && architectures.has("deepseek41"),
  "pinned llama.cpp architecture contract unexpectedly changed");
  assert([...CURATED_LLM_ARCHITECTURES].every((architecture) => architectures.has(architecture)),
    "pinned llama.cpp source is missing a reviewed curated LLM architecture");
  return architectures;
}

export async function loadPinnedArchitectures(fetchImpl = fetch) {
  const response = await fetchImpl(ARCH_SOURCE_URL, {
    headers: { "User-Agent": "CodeDweller-Release-Catalog-Verification" },
    signal: AbortSignal.timeout(30_000),
  });
  assert(response.ok, `cannot load pinned llama.cpp source: HTTP ${response.status}`);
  return parsePinnedArchitectures(await response.text());
}

// The model API's `gguf.architecture` is derived from GGUF metadata. Filename
// suffix, model family label or Transformers config are not a substitute.
export function assertRepoCompatibility(pick, model, architectures) {
  const repo = pick?.hf_repo;
  assert(typeof repo === "string" && /^[\w.-]+\/[\w.-]+$/.test(repo)
    && pick.hf_org === repo.split("/")[0], `invalid curated HF repo ${JSON.stringify(repo)}`);
  assert(model && typeof model === "object" && model.id === repo,
    `${repo}: HF model metadata does not identify this exact repository`);
  assert(model.private === false, `${repo}: HF repository is private or privacy state unknown`);
  assert(model.gated === false,
    `${repo}: HF repo is gated (${JSON.stringify(model.gated)}); anonymous Explorer cannot download weights`);
  const arch = model.gguf?.architecture;
  assert(typeof arch === "string" && arch.length > 0,
    `${repo}: HF model metadata is missing GGUF general.architecture`);
  assert(architectures instanceof Set && architectures.has(arch),
    `${repo}: GGUF architecture ${JSON.stringify(arch)} unsupported by pinned llama.cpp ${RUNTIME_SOURCE_COMMIT}`);
  assert(CURATED_LLM_ARCHITECTURES.has(arch),
    `${repo}: GGUF architecture ${JSON.stringify(arch)} has not been reviewed as a curated language model`);
  return arch;
}

function validWeightFile(file) {
  if (file?.type !== "file" || typeof file.path !== "string"
    || !file.path.toLowerCase().endsWith(".gguf") || AUXILIARY.test(file.path)) return false;
  const bytes = file.lfs?.size ?? file.size;
  // LFS presence (with non-placeholder object ID) demonstrates actual weights
  // rather than README-only/phantom files; .gguf alone is not evidence.
  return Number.isSafeInteger(bytes) && bytes >= MIN_GGUF_BYTES
    && Number.isSafeInteger(file.size) && file.size === bytes
    && typeof file.lfs?.oid === "string" && /^[a-f0-9]{64}$/i.test(file.lfs.oid);
}

export function findCompleteWeightSets(tree) {
  if (!Array.isArray(tree)) return [];
  const standalone = [];
  const sharded = new Map();
  for (const file of tree) {
    if (!validWeightFile(file)) continue;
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
  const architecture = assertRepoCompatibility(pick, model, architectures);
  const tree = await jsonResponse(`${HF_API}${repo}/tree/main?recursive=true&expand=false`, fetchImpl);
  const weightSets = findCompleteWeightSets(tree);
  assert(weightSets.length > 0,
    `${repo}: no real LFS-backed standalone GGUF weights or complete numbered model-weight shard set`);
  return { repo, architecture, weightSets: weightSets.length };
}

export async function verifyCatalog(picks, architectures, fetchImpl = fetch, output = console) {
  assert(Array.isArray(picks) && picks.length === 15,
    "Expected exactly 15 bundled MCC Explorer recommendations");
  assert(new Set(picks.map((pick) => pick?.hf_repo)).size === 15,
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
        output.log(`PASS ${String(i + j + 1).padStart(2)} ${status.value.repo} (${status.value.architecture}, ${status.value.weightSets} GGUF weight set(s))`);
      } else {
        const message = `${picks[i + j]?.hf_repo}: ${status.reason?.message ?? status.reason}`;
        failures.push(message);
        output.error(`FAIL ${String(i + j + 1).padStart(2)} ${message}`);
      }
    }
  }
  assert(failures.length === 0,
    `MCC GGUF catalog failed ${failures.length}/${picks.length} strict runtime preflight checks`);
  output.log(`Verified ${results.length}/${picks.length} ungated HF GGUF repositories have complete weight sets and architectures recognized by pinned llama.cpp ${RUNTIME_SOURCE_COMMIT}. Full model load, generation, tools and multimodal compatibility remain UNVERIFIED.`);
  return results;
}

if (import.meta.main) {
  const picks = JSON.parse(readFileSync(catalogPath, "utf8"));
  const architectures = await loadPinnedArchitectures();
  await verifyCatalog(picks, architectures);
}
