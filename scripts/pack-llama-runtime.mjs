#!/usr/bin/env node
// Package the patched llama.cpp runtime for the opt-in install flow.
//
// Gathers every file under src-tauri/binaries/llama/cuda13/ (INCLUDING the two
// gitignored CUDA DLLs cublasLt64_13.dll + ggml-cuda.dll, which live on disk but
// not in git), computes each file's sha256, and writes a manifest.json that the
// in-app installer (deps_install.rs) reads from dl.agenticcaveman.com. Then it
// prints the exact `wrangler r2 object put` commands to upload everything.
//
// Usage:
//   node scripts/pack-llama-runtime.mjs [version]
// e.g.
//   node scripts/pack-llama-runtime.mjs b9660-patched-1
//
// Nothing is uploaded automatically — it only stages files + prints commands, so
// you stay in control of what hits the bucket.

import { createHash } from "node:crypto";
import { readdirSync, readFileSync, statSync, mkdirSync, writeFileSync, rmSync } from "node:fs";
import { join, relative, dirname } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO = join(HERE, "..");
const SOURCE = join(REPO, "src-tauri", "binaries", "llama", "cuda13");
const STAGE = join(REPO, "dist", "llama-runtime");
const BUCKET = "codedweller-downloads";
const BASE_URL = "https://dl.agenticcaveman.com";

const version = process.argv[2] || "b9660-patched-1";
const keyPrefix = `llama/${version}`;

function walk(dir) {
  const out = [];
  for (const entry of readdirSync(dir)) {
    const full = join(dir, entry);
    if (statSync(full).isDirectory()) out.push(...walk(full));
    else out.push(full);
  }
  return out;
}

function sha256(path) {
  return createHash("sha256").update(readFileSync(path)).digest("hex");
}

let files;
try {
  files = walk(SOURCE);
} catch (err) {
  console.error(`Could not read ${SOURCE}\n${err.message}`);
  console.error("Make sure the patched CUDA build (incl. the gitignored DLLs) is on disk.");
  process.exit(1);
}

// wrangler `r2 object put` rejects files > 300 MiB, so anything larger is split
// into <300 MiB chunks; the in-app installer reassembles + verifies them.
const PART_SIZE = 280 * 1024 * 1024; // 280 MiB — safely under the 300 MiB cap

function sha256buf(buf) {
  return createHash("sha256").update(buf).digest("hex");
}

mkdirSync(STAGE, { recursive: true });
const partsDir = join(STAGE, "parts");
rmSync(partsDir, { recursive: true, force: true });
mkdirSync(partsDir, { recursive: true });

// Upload plan: [{ local, key }] covering whole small files (from source) and
// chunk files (from the staging dir). The manifest is uploaded last.
const uploads = [];
const manifestFiles = [];

for (const path of files) {
  const rel = relative(SOURCE, path).split("\\").join("/");
  const size = statSync(path).size;
  // dest nests under llama/cuda13/ so the installed component dir mirrors the
  // bundled `binaries/llama/cuda13/` layout the runtime resolver expects. R2
  // keys stay flat, so changing dest only requires re-uploading the manifest.
  const dest = `llama/cuda13/${rel}`;
  if (size <= PART_SIZE) {
    uploads.push({ local: path, key: `${keyPrefix}/${rel}` });
    manifestFiles.push({ url: `${BASE_URL}/${keyPrefix}/${rel}`, sha256: sha256(path), dest });
    continue;
  }

  // Split: read the whole file (fits comfortably in memory here) and slice it.
  const buf = readFileSync(path);
  const partCount = Math.ceil(buf.length / PART_SIZE);
  const parts = [];
  for (let i = 0; i < partCount; i++) {
    const slice = buf.subarray(i * PART_SIZE, Math.min((i + 1) * PART_SIZE, buf.length));
    const partName = `${rel}.part${i}`;
    const partPath = join(partsDir, `${rel.split("/").join("_")}.part${i}`);
    writeFileSync(partPath, slice);
    uploads.push({ local: partPath, key: `${keyPrefix}/parts/${partName}` });
    parts.push({ url: `${BASE_URL}/${keyPrefix}/parts/${partName}`, sha256: sha256buf(slice) });
  }
  manifestFiles.push({ sha256: sha256buf(buf), dest, parts });
  console.log(`Split ${rel} (${(size / 1048576).toFixed(0)} MiB) into ${partCount} parts`);
}

const manifest = { component: "llama-runtime", version, files: manifestFiles };
const manifestPath = join(STAGE, "manifest.json");
writeFileSync(manifestPath, JSON.stringify(manifest, null, 2));

const totalMb = (
  files.reduce((sum, f) => sum + statSync(f).size, 0) / (1024 * 1024)
).toFixed(1);

console.log(`\nStaged ${files.length} files (${totalMb} MB) for llama-runtime ${version}`);
console.log(`Manifest: ${manifestPath}\n`);
console.log("Upload commands (run in your terminal — you control what lands on R2):");
console.log("(--remote is REQUIRED: without it wrangler writes to a LOCAL emulator, not the bucket)\n");
for (const { local, key } of uploads) {
  console.log(`bunx wrangler r2 object put ${BUCKET}/${key} --file="${local}" --remote`);
}
console.log(
  `bunx wrangler r2 object put ${BUCKET}/llama/manifest.json --file="${manifestPath}" --remote`,
);
console.log(
  `\nManifest will be live at: ${BASE_URL}/llama/manifest.json (the URL the app reads)\n`,
);
