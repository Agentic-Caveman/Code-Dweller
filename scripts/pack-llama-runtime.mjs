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
import { assertRuntimeNotices, requiredRuntimeNotices } from "./runtime-license-policy.mjs";

const HERE = dirname(fileURLToPath(import.meta.url));
const REPO = join(HERE, "..");
// Lane-aware. Each backend is packaged and published separately so a user
// downloads only the runtime their hardware needs -- the ROCm bundle alone is
// ~930 MB, so a single combined "llama runtime" would be indefensible.
//
//   node scripts/pack-llama-runtime.mjs --lane vulkan [--src <dir>] [version]
//
// --src points at an assembled lane directory (upstream bundle + Code Dweller's
// patched binaries). Defaults to the historical single-lane location for cuda.
const argv = process.argv.slice(2);
function argValue(flag) {
  const i = argv.indexOf(flag);
  return i >= 0 && argv[i + 1] ? argv[i + 1] : null;
}
const LANE = argValue("--lane") || "cuda";
const VALID_LANES = ["cpu", "vulkan", "rocm", "sycl", "cuda"];
if (!VALID_LANES.includes(LANE)) {
  console.error(`Unknown lane "${LANE}". Expected one of: ${VALID_LANES.join(", ")}`);
  process.exit(1);
}
const SOURCE = argValue("--src") || join(REPO, "src-tauri", "binaries", "llama", "cuda13");
const STAGE = argValue("--out") || join(REPO, "dist", "llama-runtime");
const BUCKET = "codedweller-downloads";
const BASE_URL = "https://dl.agenticcaveman.com";

// The version names the build, so derive it from the build rather than a
// literal somebody has to remember to change. `b9660-patched-1` was the default
// here and the string in every `.dep-installed.json` while three different
// llama-server-impl.dll builds were in circulation — the label survived the
// thing it labelled, twice.
// Composite identity over the ENTIRE staged artifact: every file's relative path
// and hash, sorted by path, hashed together.
//
// The previous scheme hashed only llama-server-impl.dll. That is blind to the
// backend: during the tensor-AllReduce work roughly twenty different
// ggml-cuda.dll builds were staged -- some deliberately broken -- and every one
// of them produced the same runtime version, because the anointed file never
// changed. Any file changing must change the identity.
function artifactIdentity(files) {
  const h = createHash("sha256");
  const rows = files
    .map((f) => [relative(SOURCE, f).split("\\").join("/"), sha256(f)])
    .sort((a, b) => (a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0));
  for (const [rel, hash] of rows) {
    h.update(rel);
    h.update("\n");
    h.update(hash);
    h.update("\n");
  }
  return `${LANE}-${h.digest("hex").slice(0, 12)}`;
}

const versionArg = argv.filter((a) => !a.startsWith("--") && a !== LANE && a !== SOURCE && a !== argValue("--out"))[0] || null;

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

// The staged directory is NOT the authority. Publishing "whatever is in this
// folder" is how a stale file rides into the bucket unnoticed -- ggml-cpu-x64.dll
// sat in the bundle long after anything needed it, and nobody could say why.
// Anything present but not listed here is refused rather than shipped.
const REQUIRED = [
  "llama-server-impl.dll",
  "llama-common.dll",
  "llama.dll",
  "ggml-base.dll",
  "ggml.dll",
  "mtmd.dll",
];
const ALLOWED_PATTERNS = [
  // Code Dweller binaries
  /^ggml-(cuda|hip|sycl|vulkan)\.dll$/,
  /^ggml-cpu(-[a-z0-9]+)?\.dll$/,
  /^llama-server(-[a-z0-9-]+)?\.exe$/,
  /^llama-fit-params(-impl)?\.(dll|exe)$/,
  /^llama-calibrate-context\.exe$/,
  // CUDA runtime.
  // libomp140.x86_64.dll is the MSVC OpenMP upstream shipped through b10472;
  // b10705 replaced it with LLVM's libomp.dll plus its licence file (upstream
  // #26678, "Use LLVM's OpenMP over MSVC_DEBUG_non_redist on Windows"). Both
  // names are listed because a lane assembled from either release must package,
  // and this list is the reason the swap was noticed at all rather than shipped
  // unexamined.
  /^(cublas64_13|cublasLt64_13|cudart64_13|libomp140\.x86_64|libomp|vcomp140)\.dll$/,
  // App-local Microsoft VC143 redistributables, not developer-system DLLs.
  /^(msvcp140(?:_1|_2|_atomic_wait|_codecvt_ids)?|vcruntime140(?:_1|_threads)?|concrt140|vccorlib140)\.dll$/,
  // Licence files that ride along with a vendored runtime. Text, not code, but
  // they are a redistribution condition -- dropping them is the one packaging
  // "cleanup" that turns shipping into a licence violation.
  /^LICENSE\.llama\.cpp\.txt$/,
  /^LICENSE-LLVM-OpenMP$/,
  /^LICENSE-NVIDIA-(CUDA|CCCL|NVTX)$/,
  /^(?:LICENSE|NOTICE)-(?:MICROSOFT|INTEL|AMD|HWLOC|LEVEL-ZERO)[A-Z0-9-]*\.txt$/,
  /^LICENSE-INTEL-(?:ONEAPI|ONEMKL)-ORIGINAL\.rtf$/,
  /^THIRD-PARTY-RUNTIME-NOTICES\.txt$/,
  /^placement-management\.json$/,
  /^context-calibration\.json$/,
  // Intel oneAPI runtime shipped in upstream's SYCL bundle. These are the
  // backend's dependencies, not optional extras -- dropping them was how an
  // earlier allow-list silently broke the SYCL lane.
  /^(sycl[0-9]+|dnnl|libmmd|libimalloc|libiomp5md|libhwloc-15|svml_dispmd|pi_.*|ur_.*)\.(dll|exe)$/,
  /^mkl_[a-z0-9_.]+\.dll$/,
  /^(tbb12|tbbmalloc|tbbbind[a-z0-9_]*|tcm|tcmalloc|umf)\.dll$/,
  /^libsycl-[a-z0-9-]+\.spv$/,
  // AMD ROCm/HIP runtime shipped in upstream's ROCm bundle.
  // rocm_kpack.dll is new in b10705's ROCm bundle. Vendor runtimes cannot be
  // enumerated ahead of time, which is why this list is checked rather than
  // guessed: shipping a spare DLL costs disk, dropping a needed one costs a
  // user their GPU on hardware we cannot test.
  /^(amdhip64|amd_comgr|hiprtc|hipblas|rocblas|hipblaslt|rocsolver|rocm_kpack|msvcp140.*|hsa-runtime64)[a-z0-9_.-]*\.dll$/i,
  /^(?:libhipblaslt|origami)\.dll$/i,
  /^\.kpack\/blas_lib_gfx[0-9a-f]+\.kpack$/,
  /^(?:rocblas|hipblaslt)\/library\/(?:gfx[0-9a-f]+\/)?[A-Za-z0-9_.+-]+\.(?:hsaco|co|dat|dat\.zlib)$/,
];

let files;
try {
  files = walk(SOURCE);
} catch (err) {
  console.error(`Could not read ${SOURCE}\n${err.message}`);
  console.error("Make sure the patched CUDA build (incl. the gitignored DLLs) is on disk.");
  process.exit(1);
}

// Enforce the allowlist before anything is hashed or staged. Refuse loudly on
// an unexpected file rather than publishing it: an unexplained binary in the
// bundle is exactly the failure this is here to prevent.
{
  const names = files.map((f) => relative(SOURCE, f).split("\\").join("/"));
  const unexpected = names.filter(
    (n) => !REQUIRED.includes(n) && !ALLOWED_PATTERNS.some((re) => re.test(n)),
  );
  const missing = REQUIRED.filter((n) => !names.includes(n));
  if (missing.length) {
    console.error(`Refusing to package: required file(s) absent -> ${missing.join(", ")}`);
    process.exit(1);
  }
  if (unexpected.length) {
    console.error("Refusing to package: unexpected file(s) in the staging directory:");
    for (const n of unexpected) console.error(`  ${n}`);
    console.error("Add them to ALLOWED_PATTERNS if they belong, or remove them.");
    process.exit(1);
  }
}

// License inventories are checked for every upstream version and every lane.
// Full, applicable vendor texts must be reviewed before populating the staging tree.
const noticeNames = files.map((f) => relative(SOURCE, f).split("\\").join("/"));
assertRuntimeNotices(LANE, noticeNames);
for (const name of requiredRuntimeNotices(LANE, noticeNames)) {
  if (!readFileSync(join(SOURCE, name), "utf8").trim()) throw new Error("empty runtime license notice: " + name);
}

// Source identity comes from the assembled lane, not a CLI version override.
// Validate it before staging any objects.
const assembledManifest = join(SOURCE, "..", `${LANE}.manifest.json`);
let upstreamTag, upstreamCommit;
try {
  const src = JSON.parse(readFileSync(assembledManifest, "utf8"));
  ({ upstreamTag, upstreamCommit } = src);
  if (!upstreamTag || !upstreamCommit) throw new Error("no upstreamTag/upstreamCommit in it");
} catch (err) {
  console.error(`Refusing to package: cannot read upstream identity from ${assembledManifest}`);
  console.error(`  ${err.message}`);
  console.error("Pack from an assembled lane with its source manifest.");
  process.exit(1);
}

const computedVersion = artifactIdentity(files);
const version = versionArg || computedVersion;
if (LANE === "cuda" && upstreamTag === "b12815") {
  const required = [
    "llama-server.exe", "llama-fit-params.exe", "llama-fit-params-impl.dll",
    "ggml-cuda.dll", "cublas64_13.dll", "cublasLt64_13.dll", "cudart64_13.dll",
    "msvcp140.dll", "vcruntime140.dll", "vcruntime140_1.dll", "vcomp140.dll",
    ...["x64", "sse42", "sandybridge", "haswell", "skylakex", "cannonlake", "cascadelake", "icelake", "alderlake"]
      .map((variant) => `ggml-cpu-${variant}.dll`),
    "LICENSE.llama.cpp.txt", "LICENSE-NVIDIA-CUDA", "LICENSE-NVIDIA-CCCL", "LICENSE-NVIDIA-NVTX",
    "placement-management.json",
    "llama-calibrate-context.exe", "context-calibration.json",
  ];
  try {
    const names = new Set(files.map((f) => relative(SOURCE, f).split("\\").join("/")));
    const missing = required.filter((name) => !names.has(name));
    if (missing.length) throw new Error("missing production dependencies: " + missing.join(", "));
    if (upstreamCommit !== "2a8bf0f593472159d8805e9c2a6efb482634db05") throw new Error("wrong b12815 source commit");
    if (version !== computedVersion) throw new Error("version must equal the computed artifact-v2 identity");
    if (names.has("libomp.dll") && !names.has("LICENSE-LLVM-OpenMP")) throw new Error("missing LLVM OpenMP license");
    const marker = JSON.parse(readFileSync(join(SOURCE, "placement-management.json"), "utf8"));
    if (marker.schema !== 1 || marker.protocol !== "graph-placement-observed-v4"
      || !["llama-common.dll", "llama-server-impl.dll", "llama-server.exe"].every((name) =>
        marker.files?.[name] === sha256(join(SOURCE, name)))) {
      throw new Error("placement-management capability does not match the exact runtime binaries");
    }
    const calibration = JSON.parse(readFileSync(join(SOURCE, "context-calibration.json"), "utf8"));
    if (calibration.schema !== 1 || calibration.protocol !== "context-calibration-v8"
      || !["pipelineControl", "embeddedMtpMetadata", "embeddedMtpRetainedWeights",
        "retainedAllocationProof", "retainedPipelineBatch", "retainedInteractiveComparison", "retainedVisionExecution"]
        .every((name) => calibration[name] === true)
      || !["llama-calibrate-context.exe", "llama.dll", "llama-common.dll", "ggml-cuda.dll",
        "mtmd.dll", "llama-server-impl.dll"].every((name) => calibration.files?.[name])
      || !Object.entries(calibration.files).every(([name, hash]) =>
        names.has(name) && hash === sha256(join(SOURCE, name)))) {
      throw new Error("retained calibration capability does not match the exact runtime binaries");
    }
  } catch (err) {
    console.error(`Refusing to package b12815 CUDA: ${err.message}`);
    process.exit(1);
  }
}
// Keys are namespaced per lane for independent downloads. Release activation
// requires a complete same-upstream five-lane lock: llama/<lane>/<artifact-id>/...
const keyPrefix = `llama/${LANE}/${version}`;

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
  // This notice describes the exact patched SOURCE of this release and is
  // part of the composite identity. It must live at the component root,
  // rather than being overwritten by an older hard-coded installer notice.
  // Other runtime DLLs are lane-local.
  const dest = rel === "LICENSE.llama.cpp.txt" ? rel : `llama/${LANE}/${rel}`;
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

// Upstream identity is READ FROM THE ASSEMBLED LANE, not typed here. It used to
// be the literals "b10472"/"60eeeb608", which meant packing a lane built on any
// other base stamped it with the wrong upstream and nothing complained -- the
// same failure mode as the `b9660-patched-1` version label that outlived three
// different DLLs. assemble-lanes writes <lane>.manifest.json next to the lane
// directory it produces; that file is the authority, and packing refuses rather
// than guessing when it is absent.
const manifest = {
  component: "llama-runtime",
  lane: LANE,
  version,
  identityScheme: "artifact-v2",
  upstreamTag,
  upstreamCommit,
  files: manifestFiles,
};
const manifestPath = join(STAGE, `${LANE}-manifest.json`);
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
  // Per-lane key. A flat llama/manifest.json here would have each lane's
  // publish overwrite the previous one -- last lane wins, and every per-lane URL
  // the installer requests 404s.
  `bunx wrangler r2 object put ${BUCKET}/${keyPrefix}/manifest.json --file="${manifestPath}" --remote`,
);
console.log(
  `\nVersioned manifest: ${BASE_URL}/${keyPrefix}/manifest.json. Do not activate individual live manifests until the complete five-lane release passes parity verification.\n`,
);
