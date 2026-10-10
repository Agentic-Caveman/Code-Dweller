// Public release admission: installed experimental CUDA != published runtime.
// Validate the actual runtime each fresh install downloads, on every lane.
// Architecture parser support is necessary, NOT proof of full model execution.
const origin = "https://dl.agenticcaveman.com";
const baseCommit = "d81235049384534c167caea52b85a694f6103d14";
const lanes = ["cuda", "cpu", "vulkan", "sycl", "rocm"];
const testedCuda = {
  "llama-server-impl.dll": "2f1d33d421c43cf86dcd3624d0c1892bc077f004691ede5bba988a027e5d3c72",
  "ggml-cuda.dll": "3bb7d19c2fa7cccb77d81660edb21b05c0fa28de14745b8b6bcdc92027fb80fd",
};
for (const lane of lanes) {
  const url = origin + "/llama/" + lane + "/manifest.json";
  const response = await fetch(url, { signal: AbortSignal.timeout(25_000) });
  if (!response.ok) throw new Error(lane + ": runtime manifest HTTP " + response.status + " at " + url);
  const manifest = await response.json();
  const base = String(manifest.upstreamCommit ?? "");
  if (base !== baseCommit && base !== baseCommit.slice(0, 9)) {
    throw new Error(lane + ": published llama.cpp " + (manifest.upstreamTag ?? "unknown") +
      "/" + (base || "unknown") + " does not support the curated v0.6.0 architecture set");
  }
  if (manifest.lane !== lane || manifest.component !== "llama-runtime" ||
      manifest.identityScheme !== "artifact-v2" || !Array.isArray(manifest.files)) {
    throw new Error(lane + ": malformed or wrong-lane llama.cpp artifact manifest");
  }
  const files = new Map();
  for (const file of manifest.files) {
    const name = file.dest?.split("/").pop();
    if (!name || files.has(name) || !/^[a-f0-9]{64}$/.test(file.sha256 ?? "")) {
      throw new Error(lane + ": invalid/duplicate runtime file checksum");
    }
    files.set(name, file.sha256);
  }
  for (const name of ["llama-server-impl.dll", "llama-common.dll", "llama.dll", "ggml-base.dll"]) {
    if (!files.has(name)) throw new Error(lane + ": missing runtime dependency " + name);
  }
  if (lane === "cuda") {
    for (const [name, hash] of Object.entries(testedCuda)) {
      if (files.get(name) !== hash) {
        throw new Error("CUDA published " + name + " differs from experimentally tested v0.6.0");
      }
    }
  }
  console.log("PASS " + lane + ": published v0.6.0; " + manifest.files.length + " verified entries");
}
console.log("All lanes have compatible parser-generation manifests; model load/decode needs separate validation.");
