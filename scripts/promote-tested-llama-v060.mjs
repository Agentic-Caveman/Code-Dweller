#!/usr/bin/env bun
// Stage the exact Oct 7 llama.cpp artifact locally. Never contact R2 or
// modify the tested experimental installation. Publication is a separate act.
import {
  constants, copyFileSync, createReadStream, existsSync, lstatSync, mkdirSync,
  readFileSync, readdirSync, realpathSync, statSync, unlinkSync, writeFileSync,
} from "node:fs";
import { createHash } from "node:crypto";
import { spawnSync } from "node:child_process";
import { dirname, isAbsolute, join, relative, resolve, sep } from "node:path";
import { fileURLToPath } from "node:url";

const repo = resolve(dirname(fileURLToPath(import.meta.url)), "..");
const lockPath = join(repo, "src-tauri", "resources", "llama-runtime-v060-lock.json");
const lock = JSON.parse(readFileSync(lockPath, "utf8"));
const stage = join(repo, "dist", "llama-v060-promotion");
const dataRoot = join(stage, "disposable-dev-data");
const component = join(dataRoot, "deps", "llama-runtime");
const laneDir = join(component, "llama", "cuda");
const packOutput = join(repo, "dist", "llama-runtime");
const manifestPath = join(packOutput, "cuda-manifest.json");
const sourceManifest = join(component, "llama", "cuda.manifest.json");
const markerPath = join(component, ".dep-installed.json");
const transientLaneLicense = join(laneDir, "LICENSE.llama.cpp.txt");
const packer = join(repo, "scripts", "pack-llama-runtime.mjs");
const sourcePatch = join(repo, lock.sourcePatch);
const sourceExpected = lock.upstreamCommit;
const args = process.argv.slice(2);

function option(name) {
  const index = args.indexOf(name);
  if (index < 0 || !args[index + 1] || args[index + 1].startsWith("--")) {
    throw new Error(`required argument ${name} <absolute path> is missing`);
  }
  return resolve(args[index + 1]);
}
const verifyOnly = args.includes("--verify-only");
const source = option("--source-root");
const installed = option("--installed-root");
const supported = new Set(["--source-root", "--installed-root", "--verify-only"]);
for (let i = 0; i < args.length; ++i) {
  if (!supported.has(args[i])) throw new Error(`unsupported option ${args[i]}`);
  if (args[i] !== "--verify-only") ++i;
}
if (!isAbsolute(source) || !isAbsolute(installed)) throw new Error("absolute source paths required");

function requireThat(condition, message) {
  if (!condition) throw new Error(message);
}
function child(command, argv, cwd = repo) {
  const result = spawnSync(command, argv, {
    cwd, encoding: "utf8", windowsHide: true, timeout: 120_000,
    maxBuffer: 8 * 1024 * 1024,
  });
  requireThat(!result.error && result.status === 0,
    `command failed: ${command} ${argv.join(" ")}\n${result.stderr || result.error || ""}`);
  return result.stdout;
}
async function hashFile(path) {
  const hash = createHash("sha256");
  for await (const chunk of createReadStream(path)) hash.update(chunk);
  return hash.digest("hex");
}
async function fileEvidence(file, expected) {
  const actual = lstatSync(file);
  requireThat(actual.isFile() && !actual.isSymbolicLink(),
    `refusing non-regular source/staged file: ${file}`);
  requireThat(actual.size === expected.bytes,
    `size changed for ${file}: expected ${expected.bytes}, got ${actual.size}`);
  requireThat((await hashFile(file)) === expected.sha256, `SHA-256 changed for ${file}`);
}
function listFiles(root, prefix = "") {
  const result = [];
  for (const entry of readdirSync(join(root, prefix), { withFileTypes: true })) {
    const next = prefix ? `${prefix}/${entry.name}` : entry.name;
    requireThat(!entry.isSymbolicLink(), `symlink in staged component: ${next}`);
    if (entry.isDirectory()) result.push(...listFiles(root, next));
    else {
      requireThat(entry.isFile(), `unexpected filesystem entry: ${next}`);
      if (next !== ".dep-installed.json") result.push(next);
    }
  }
  return result.sort();
}
async function componentIdentity(root) {
  const names = listFiles(root);
  requireThat(JSON.stringify(names) === JSON.stringify(lock.files.map((f) => f.path).sort()),
    `component has missing/unexpected files: ${root}`);
  const hash = createHash("sha256");
  for (const name of names) {
    const entry = lock.files.find((f) => f.path === name);
    await fileEvidence(join(root, ...name.split("/")), entry);
    hash.update(`${name}\n${entry.sha256}\n`);
  }
  return hash.digest("hex");
}
function ensureSafeOutput(root) {
  const abs = resolve(root);
  requireThat(abs.startsWith(resolve(repo, "dist") + sep),
    `refusing to write outside dev dist: ${abs}`);
  let parent = abs;
  while (parent !== repo && parent !== dirname(parent)) {
    if (existsSync(parent)) requireThat(!lstatSync(parent).isSymbolicLink(), `output symlink: ${parent}`);
    parent = dirname(parent);
  }
}
async function verifySource() {
  requireThat(existsSync(sourcePatch), "source patch absent");
  requireThat((await hashFile(sourcePatch)) === lock.sourcePatchSha256,
    "frozen v0.6.0 source patch checksum drifted");
  requireThat(child("git", ["-C", source, "rev-parse", "HEAD"]).trim() === sourceExpected,
    "llama.cpp source HEAD is not the locked v0.6.0 upstream commit");
  const diff = child("git", ["-C", source, "diff", "--binary", "--no-ext-diff", "HEAD", "--"]);
  requireThat(createHash("sha256").update(diff).digest("hex") === lock.sourcePatchSha256,
    "source dirty diff differs from the locked tested patch");
  child("git", ["-C", source, "apply", "--reverse", "--check", sourcePatch]);
  const cudaSource = readFileSync(join(source, "ggml", "src", "ggml-cuda", "ggml-cuda.cu"), "utf8");
  requireThat(!cudaSource.includes("ar-worker.hpp") && !cudaSource.includes("TAG_AR_CONCURRENT_LAUNCH"),
    "superseded CUDA launch worker was reintroduced into the tested source");
  requireThat(!readFileSync(sourcePatch, "utf8").includes("ar-worker.hpp"),
    "source patch unexpectedly contains the obsolete untracked AR worker");
}
async function assertNoLegacyLauncher(path) {
  const marker = Buffer.from(lock.oct7Cuda.removedLauncherMarker);
  let tail = Buffer.alloc(0);
  for await (const chunk of createReadStream(path)) {
    const data = Buffer.concat([tail, chunk]);
    requireThat(data.indexOf(marker) === -1, "Oct 5 AllReduce launch-worker DLL was substituted");
    tail = data.subarray(Math.max(0, data.length - marker.length + 1));
  }
}
async function stageSnapshot() {
  ensureSafeOutput(component);
  mkdirSync(component, { recursive: true });
  for (const entry of lock.files) {
    const input = join(installed, ...entry.path.split("/"));
    const output = join(component, ...entry.path.split("/"));
    await fileEvidence(input, entry);
    mkdirSync(dirname(output), { recursive: true });
    if (!existsSync(output)) copyFileSync(input, output, constants.COPYFILE_EXCL);
    await fileEvidence(output, entry);
  }
  requireThat((await componentIdentity(component)) === lock.componentSha256,
    "disposable dev app-data component identity does not match Oct 7");
  if (!existsSync(markerPath)) {
    writeFileSync(markerPath, JSON.stringify({
      version: lock.installedVersion,
      installedAt: new Date().toISOString(),
      identitySha256: lock.componentSha256,
      identityScheme: lock.identityScheme,
      lane: lock.lane,
    }), { flag: "wx" });
  }
  const marker = JSON.parse(readFileSync(markerPath, "utf8"));
  requireThat(marker.version === lock.installedVersion &&
    marker.identityScheme === "artifact-v2" &&
    marker.identitySha256 === lock.componentSha256 &&
    marker.lane === "cuda", "disposable app-data install marker differs from locked identity");
}
async function validatePackedManifest() {
  const manifest = JSON.parse(readFileSync(manifestPath, "utf8"));
  requireThat(manifest.component === "llama-runtime" && manifest.lane === "cuda" &&
    manifest.identityScheme === "artifact-v2" &&
    manifest.upstreamTag === lock.upstreamTag &&
    manifest.upstreamCommit === sourceExpected, "pack manifest provenance incorrect");
  requireThat(/^cuda-[0-9a-f]{12}$/.test(manifest.version), "pack manifest version is not content-addressed");
  const expected = lock.files;
  requireThat(manifest.files.length === expected.length, "manifest omitted a required runtime file");
  const seen = new Set();
  const manifestDigest = createHash("sha256");
  const shaByDestination = new Map();
  for (const file of manifest.files) {
    const evidence = expected.find((entry) => entry.path === file.dest);
    requireThat(!!evidence && !seen.has(file.dest), `unexpected/duplicate manifest dest ${file.dest}`);
    seen.add(file.dest);
    shaByDestination.set(file.dest, file.sha256);
    requireThat(file.sha256 === evidence.sha256, `manifest SHA mismatch: ${file.dest}`);
    if (file.parts) {
      const name = file.dest.slice("llama/cuda/".length);
      requireThat(file.dest.startsWith("llama/cuda/"), "root notice must never be multipart");
      const digest = createHash("sha256");
      for (let i = 0; i < file.parts.length; i++) {
        const part = file.parts[i];
        const expectedUrl = `https://dl.agenticcaveman.com/llama/cuda/${manifest.version}/parts/${name}.part${i}`;
        requireThat(part.url === expectedUrl, `unexpected chunk URL: ${part.url}`);
        const local = join(packOutput, "parts", `${name}.part${i}`);
        requireThat((await hashFile(local)) === part.sha256, `bad chunk checksum: ${local}`);
        for await (const chunk of createReadStream(local)) digest.update(chunk);
      }
      requireThat(digest.digest("hex") === evidence.sha256, `chunk reassembly hash drift: ${file.dest}`);
    } else {
      const name = file.dest.startsWith("llama/cuda/")
        ? file.dest.slice("llama/cuda/".length)
        : file.dest;
      requireThat(file.url === `https://dl.agenticcaveman.com/llama/cuda/${manifest.version}/${name}`,
        `unexpected direct artifact URL: ${file.url}`);
    }
  }
  for (const entry of lock.files) {
    requireThat(shaByDestination.get(entry.path) === entry.sha256,
      `manifest cannot reproduce exact component: ${entry.path}`);
    manifestDigest.update(`${entry.path}\n${entry.sha256}\n`);
  }
  requireThat(manifestDigest.digest("hex") === lock.componentSha256,
    "manifest file set would not restore the exact Oct 7 full component identity");
  return manifest;
}

async function main() {
  requireThat(process.platform === "win32", "promotion requires an authenticated Windows artifact source");
  requireThat(lock.component === "llama-runtime" && lock.lane === "cuda" &&
    lock.identityScheme === "artifact-v2" && lock.files.length === 16,
    "unexpected v0.6.0 lockfile schema");
  requireThat(lock.oct7Cuda.currentSha256 ===
    lock.files.find((item) => item.path === "llama/cuda/ggml-cuda.dll")?.sha256,
    "October 7 CUDA DLL is not pinned correctly");
  await verifySource();
  requireThat((await componentIdentity(installed)) === lock.componentSha256,
    "live tested runtime changed; refusing promotion");
  await assertNoLegacyLauncher(join(installed, "llama", "cuda", "ggml-cuda.dll"));
  if (!verifyOnly) await stageSnapshot();
  requireThat(existsSync(component) && (await componentIdentity(component)) === lock.componentSha256,
    "staged disposable dev app-data snapshot is incomplete or has changed");

  if (!verifyOnly) {
    ensureSafeOutput(packOutput);
    requireThat(!existsSync(packOutput), "dist/llama-runtime already exists; refusing to overwrite another packing run");
    requireThat(!existsSync(sourceManifest), "assembled provenance manifest already exists");
    requireThat(!existsSync(transientLaneLicense),
      "temporary packer lane license already exists; refusing to overwrite it");
    const assembled = {
      lane: "cuda", upstreamTag: lock.upstreamTag, upstreamCommit: sourceExpected,
      sourcePatchSha256: lock.sourcePatchSha256,
      testedComponentSha256: lock.componentSha256,
    };
    writeFileSync(sourceManifest, JSON.stringify(assembled, null, 2), { flag: "wx" });
    let packStdout;
    try {
      // Packer reads one flat lane source. The manifest will install this at
      // component root, while our disposable snapshot retains exactly one copy.
      copyFileSync(join(component, "LICENSE.llama.cpp.txt"), transientLaneLicense, constants.COPYFILE_EXCL);
      packStdout = child(process.execPath, [packer, "--lane", "cuda", "--src", laneDir]);
    } finally {
      if (existsSync(transientLaneLicense)) unlinkSync(transientLaneLicense);
      unlinkSync(sourceManifest);
    }
    const manifest = await validatePackedManifest();
    requireThat((await componentIdentity(component)) === lock.componentSha256,
      "packing mutated the disposable installed component");
    const blockers = [
      "CUDA ARCHITECTURE COVERAGE: tested DLL targets SM86/SM120 only, but existing CUDA lane serves Blackwell, modern, and legacy NVIDIA cards.",
      "NO RELEASE SMOKE: staged bytes, exact manifest reconstruction and disposable app-data layout are validated; llama.cpp workloads and actual Rust installer have not yet been exercised by this script.",
    ];
    requireThat(manifest.files.some((f) => f.dest === "LICENSE.llama.cpp.txt"),
      "installer-compatible root provenance notice missing from manifest");
    const report = {
      testedComponentSha256: lock.componentSha256,
      testedVersion: lock.installedVersion,
      stagedAppData: relative(repo, component).replaceAll("\\", "/"),
      packManifest: relative(repo, manifestPath).replaceAll("\\", "/"),
      packManifestVersion: manifest.version,
      files: manifest.files.length,
      publishReady: false,
      blockers,
    };
    writeFileSync(join(stage, "promotion-report.json"), JSON.stringify(report, null, 2) + "\n", { flag: "wx" });
    const immutablePlan = packStdout.split(/\r?\n/).filter((line) =>
      !line.includes("wrangler r2 object put") || !line.includes("/llama/cuda/manifest.json"));
    writeFileSync(join(stage, "R2-UPLOAD-PLAN-NOT-PUBLISHED.txt"),
      "INERT PLAN ONLY — DO NOT RUN until the blockers in promotion-report.json are resolved.\n" +
      "Only immutable, versioned objects are listed. The PUBLIC MANIFEST POINTER COMMAND IS OMITTED.\n" +
      "These commands are NOT invoked by the promotion script.\n\n" + immutablePlan.join("\n"),
      { flag: "wx" });
  } else {
    const manifest = await validatePackedManifest();
    requireThat((await componentIdentity(component)) === lock.componentSha256,
      "verify-only stage identity changed");
    console.log(`VERIFY_ONLY_PASS full-component=${lock.componentSha256} packaged=${manifest.version}`);
    return;
  }
  console.log(`PROMOTION_STAGED full-component=${lock.componentSha256}`);
  console.log(`DEV_DATA_ROOT=${dataRoot}`);
  console.log(`MANIFEST=${manifestPath}`);
  console.log(`UPLOAD_PLAN=${join(stage, "R2-UPLOAD-PLAN-NOT-PUBLISHED.txt")}`);
  console.log("PUBLISH_READY=false (see promotion-report.json)");
}

main().catch((error) => {
  console.error(`V060_PROMOTION_FAILED: ${error.stack || error}`);
  process.exitCode = 1;
});
