// Public release gate against one upstream revision and five verified runtime lanes.
// Compare the five published manifests to their locked hashes and inventories;
// do not re-download or re-hash immutable DLLs on every release gate run.
import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { resolve } from "node:path";
import { validateRuntimeLicenseLock } from "./runtime-license-policy.mjs";

export const ORIGIN = "https://dl.agenticcaveman.com";
export const LANES = Object.freeze(["cuda", "cpu", "vulkan", "sycl", "rocm"]);
export const LOCK = JSON.parse(readFileSync(
  resolve(import.meta.dir, "../src-tauri/resources/llama-runtime-lock.json"), "utf8",
));
const HEX = /^[a-f0-9]{64}$/;
const REQUIRED = ["llama-server.exe", "llama-server-impl.dll", "llama-common.dll",
  "llama.dll", "ggml-base.dll", "ggml.dll", "mtmd.dll"];
const BACKEND = { cuda: "ggml-cuda.dll", cpu: "ggml-cpu-x64.dll",
  vulkan: "ggml-vulkan.dll", sycl: "ggml-sycl.dll", rocm: "ggml-hip.dll" };
const hash = (bytes) => createHash("sha256").update(bytes).digest("hex");
function requireThat(ok, message) { if (!ok) throw new Error(message); }

export function validateRuntimeLock(lock) {
  requireThat(lock?.schemaVersion === 3 && lock.component === "llama-runtime"
    && lock.identityScheme === "artifact-v2"
    && LANES.every((name) => {
      const pin = lock.lanes?.[name];
      return pin && /^(?:v\d+\.\d+\.\d+|b\d+)$/.test(pin.upstreamTag ?? "")
        && /^[a-f0-9]{40}$/.test(pin.upstreamCommit ?? "")
        && HEX.test(pin.sourceArchitectureSha256 ?? "")
        && Number.isSafeInteger(pin.sourceArchitectureCount) && pin.sourceArchitectureCount > 0
        && HEX.test(pin.manifestSha256 ?? "") && HEX.test(pin.componentSha256 ?? "")
        && new RegExp("^" + name + "-[a-f0-9]{12}$").test(pin.version ?? "")
        && Array.isArray(pin.files) && pin.files.length > 0;
    })
    && Object.keys(lock.lanes).length === LANES.length,
  "invalid or incomplete five-lane release lock");
  const baseline = lock.lanes.cuda;
  const mismatched = LANES.filter((lane) => {
    const pin = lock.lanes[lane];
    return pin.upstreamTag !== baseline.upstreamTag || pin.upstreamCommit !== baseline.upstreamCommit
      || pin.sourceArchitectureSha256 !== baseline.sourceArchitectureSha256
      || pin.sourceArchitectureCount !== baseline.sourceArchitectureCount;
  });
  requireThat(mismatched.length === 0,
    "llama.cpp upstream version parity violation: all five lanes must share the same tag, commit and architecture source. "
      + LANES.map((lane) => `${lane}=${lock.lanes[lane].upstreamTag}@${lock.lanes[lane].upstreamCommit}`).join(", "));
}

export function verifyPinnedManifest(bytes, lane, lock = LOCK) {
  validateRuntimeLock(lock);
  const pin = lock.lanes[lane];
  requireThat(pin && HEX.test(pin.manifestSha256 ?? ""), lane + ": missing manifest pin");
  requireThat(hash(bytes) === pin.manifestSha256,
    lane + ": published manifest SHA-256 differs from release lock");
  const manifest = JSON.parse(Buffer.from(bytes).toString("utf8"));
  requireThat(manifest.component === "llama-runtime" && manifest.lane === lane
    && manifest.identityScheme === "artifact-v2"
    && manifest.upstreamTag === pin.upstreamTag
    && manifest.upstreamCommit === pin.upstreamCommit
    && manifest.version === pin.version
    && Array.isArray(manifest.files) && manifest.files.length === pin.files?.length,
  lane + ": wrong source/version/lane/file count");
  const expected = new Map(pin.files.map((file) => [file.path, file]));
  requireThat(expected.size === pin.files.length, lane + ": duplicate lock path");
  const seenPaths = new Set(), seenUrls = new Set();
  const groups = [];
  const prefix = ORIGIN + "/llama/" + lane + "/";
  // The public manifest can reuse unchanged immutable files from an older
  // content-addressed lane bundle. Pin the complete manifest SHA, require
  // same-lane immutable versioned URLs, and hash the referenced bytes.
  const pinnedObjectUrl = (url, suffix) => {
    if (typeof url !== "string" || !url.startsWith(prefix)) return false;
    const relativeUrl = url.slice(prefix.length);
    const separator = relativeUrl.indexOf("/");
    return separator > 0
      && new RegExp("^" + lane + "-[a-f0-9]{12}$").test(relativeUrl.slice(0, separator))
      && relativeUrl.slice(separator + 1) === suffix;
  };
  const destPrefix = "llama/" + lane + "/";
  for (const file of manifest.files) {
    const path = file?.dest;
    requireThat(typeof path === "string"
      && (path === "LICENSE.llama.cpp.txt" || path.startsWith(destPrefix))
      && !path.includes("\\")
      && !path.split("/").some((part) => part === "" || part === "." || part === "..")
      && !seenPaths.has(path.toLowerCase()),
    lane + ": unsafe or duplicate installed destination");
    seenPaths.add(path.toLowerCase());
    const saved = expected.get(path);
    requireThat(saved && HEX.test(file.sha256 ?? "") && file.sha256 === saved.sha256
      && Number.isSafeInteger(saved.bytes) && saved.bytes > 0,
    lane + ": unexpected destination or wrong file checksum " + path);
    const relative = path === "LICENSE.llama.cpp.txt" ? path : path.slice(destPrefix.length);
    const objects = [];
    if (typeof file.url === "string" && file.parts === undefined) {
      requireThat(pinnedObjectUrl(file.url, relative), lane + ": unpinned file URL " + path);
      objects.push({ url: file.url, sha256: file.sha256 });
    } else {
      requireThat(file.url === undefined && Array.isArray(file.parts)
        && file.parts.length >= 2, lane + ": invalid split file " + path);
      for (const [i, part] of file.parts.entries()) {
        requireThat(HEX.test(part?.sha256 ?? "")
          && pinnedObjectUrl(part.url, "parts/" + relative + ".part" + i),
        lane + ": invalid split part " + path);
        objects.push({ url: part.url, sha256: part.sha256 });
      }
    }
    for (const object of objects) {
      requireThat(!seenUrls.has(object.url), lane + ": duplicate immutable URL");
      seenUrls.add(object.url);
    }
    groups.push({ path, bytes: saved.bytes, sha256: file.sha256, objects });
  }
  requireThat(expected.size === seenPaths.size
    && [...expected.keys()].every((path) => seenPaths.has(path.toLowerCase())),
  lane + ": missing locked file");
  for (const name of [...REQUIRED, BACKEND[lane]]) {
    requireThat(seenPaths.has((destPrefix + name).toLowerCase()),
      lane + ": missing runtime dependency " + name);
  }
  const identity = hash([...groups]
    .sort((a, b) => a.path < b.path ? -1 : a.path > b.path ? 1 : 0)
    .map((file) => file.path + "\n" + file.sha256 + "\n").join(""));
  requireThat(identity === pin.componentSha256,
    lane + ": installed-component SHA-256 identity " + identity
      + " differs from release lock " + pin.componentSha256);
  return groups;
}

export async function verifyPublishedRuntime({ lock = LOCK, fetchImpl = fetch,
  output = console } = {}) {
  validateRuntimeLock(lock);
  validateRuntimeLicenseLock(lock);
  const result = [];
  for (const lane of LANES) {
    const url = ORIGIN + "/llama/" + lane + "/manifest.json";
    const response = await fetchImpl(url, {
      redirect: "manual", signal: AbortSignal.timeout(30000),
    });
    requireThat(response.status === 200, lane + ": manifest HTTP " + response.status);
    const groups = verifyPinnedManifest(Buffer.from(await response.arrayBuffer()), lane, lock);
    const objects = groups.reduce((sum, item) => sum + item.objects.length, 0);
    result.push({ lane, version: lock.lanes[lane].version, files: groups.length,
      objects, manifestVerified: true });
    output.log("PASS " + lane + " " + lock.lanes[lane].upstreamTag + " " + lock.lanes[lane].version + ": "
      + groups.length + " locked file hashes, " + objects + " pinned object references");
  }
  output.log("All five published runtime manifests match the release lock. "
    + "Previously verified object bytes are not re-downloaded; "
    + "model load/generation remains a separate test.");
  return result;
}

if (import.meta.main) {
  requireThat(process.argv.length === 2,
    "Usage: bun scripts/verify-published-llama-runtime.mjs");
  await verifyPublishedRuntime();
}
