import { expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { spawnSync } from "node:child_process";

const sha = (bytes: Uint8Array | string) => createHash("sha256").update(bytes).digest("hex");
const sourceCommit = "2a8bf0f593472159d8805e9c2a6efb482634db05";
const names = [
  "llama-server.exe", "llama-server-impl.dll", "llama-common.dll", "llama.dll", "ggml.dll", "ggml-base.dll", "mtmd.dll",
  "llama-fit-params.exe", "llama-fit-params-impl.dll", "llama-calibrate-context.exe", "ggml-cuda.dll", "cublas64_13.dll", "cublasLt64_13.dll", "cudart64_13.dll",
  ...["x64", "sse42", "sandybridge", "haswell", "skylakex", "cannonlake", "cascadelake", "icelake", "alderlake"].map((v) => `ggml-cpu-${v}.dll`),
  "LICENSE.llama.cpp.txt", "LICENSE-NVIDIA-CUDA", "LICENSE-NVIDIA-CCCL", "LICENSE-NVIDIA-NVTX", "vcomp140.dll",
  "msvcp140.dll", "vcruntime140.dll", "vcruntime140_1.dll",
  "LICENSE-MICROSOFT-VC-RUNTIME.txt", "THIRD-PARTY-RUNTIME-NOTICES.txt",
];

function fixture(run: (args: { src: string; root: string; pack: (...extra: string[]) => ReturnType<typeof spawnSync> }) => void) {
  const root = mkdtempSync(join(tmpdir(), "cdw-runtime-pack-"));
  try {
    const src = join(root, "cuda");
    mkdirSync(src);
    mkdirSync(join(root, "scripts"));
    const script = join(root, "scripts", "pack-llama-runtime.mjs");
    copyFileSync(resolve(import.meta.dir, "../scripts/pack-llama-runtime.mjs"), script);
    copyFileSync(resolve(import.meta.dir, "../scripts/runtime-license-policy.mjs"), join(root, "scripts", "runtime-license-policy.mjs"));
    for (const name of names) writeFileSync(join(src, name), `fixture ${name}`);
    writeFileSync(join(root, "cuda.manifest.json"), JSON.stringify({ upstreamTag: "b12815", upstreamCommit: sourceCommit }));
    writeFileSync(join(src, "placement-management.json"), JSON.stringify({
      schema: 1, protocol: "graph-placement-observed-v4", files: Object.fromEntries(
        ["llama-server.exe", "llama-common.dll", "llama-server-impl.dll"].map((name) => [name, sha(readFileSync(join(src, name)))])
      ),
    }));
    writeFileSync(join(src, "context-calibration.json"), JSON.stringify({
      schema: 1, protocol: "context-calibration-v8", pipelineControl: true,
      embeddedMtpMetadata: true, embeddedMtpRetainedWeights: true,
      retainedAllocationProof: true, retainedPipelineBatch: true, retainedInteractiveComparison: true, retainedVisionExecution: true,
      files: Object.fromEntries(names.filter((name) => /\.(dll|exe)$/.test(name)).map((name) => [name, sha(readFileSync(join(src, name)))])),
    }));
    run({ src, root, pack: (...extra) => spawnSync(process.execPath, [script, "--lane", "cuda", "--src", src, ...extra], { encoding: "utf8" }) });
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
}

test("b12815 packaging produces an immutable identity and includes capability and license notices", () => fixture(({ root, src, pack }) => {
  const result = pack();
  expect(result.status).toBe(0);
  const manifest = JSON.parse(readFileSync(join(root, "dist", "llama-runtime", "cuda-manifest.json"), "utf8"));
  const all = [...names, "placement-management.json", "context-calibration.json"].sort();
  const identity = sha(all.map((name) => `${name}\n${sha(readFileSync(join(src, name)))}\n`).join(""));
  expect(manifest.version).toBe(`cuda-${identity.slice(0, 12)}`);
  expect(manifest.upstreamCommit).toBe(sourceCommit);
  expect(manifest.files.length).toBe(all.length);
  for (const name of all) {
    const dest = name === "LICENSE.llama.cpp.txt" ? name : `llama/cuda/${name}`;
    const file = manifest.files.find((f: { dest: string }) => f.dest === dest);
    expect(file?.sha256).toBe(sha(readFileSync(join(src, name))));
    expect(file?.url).toBe(`https://dl.agenticcaveman.com/llama/cuda/${manifest.version}/${name}`);
  }
}));

test("b12815 packaging rejects stale capability, missing dependency, and overridden identity", () => fixture(({ src, pack }) => {
  const server = join(src, "llama-server.exe");
  const original = readFileSync(server);
  writeFileSync(server, "changed runtime");
  let result = pack();
  expect(result.status).not.toBe(0);
  expect(result.stderr.toString()).toContain("capability does not match");
  writeFileSync(server, original);
  result = pack("cuda-000000000000");
  expect(result.status).not.toBe(0);
  expect(result.stderr.toString()).toContain("computed artifact-v2 identity");
  rmSync(join(src, "llama-fit-params.exe"));
  result = pack();
  expect(result.status).not.toBe(0);
  expect(result.stderr.toString()).toContain("missing production dependencies");
}));

test("b12815 packaging rejects a missing required Visual C++ runtime", () => fixture(({ src, pack }) => {
  rmSync(join(src, "vcruntime140_1.dll"));
  const result = pack();
  expect(result.status).not.toBe(0);
  expect(result.stderr.toString()).toContain("vcruntime140_1.dll");
}));

// The production packer must reject incomplete notices even with otherwise valid capability receipts.
test("packaging rejects a missing runtime vendor notice", () => fixture(({ src, pack }) => {
  rmSync(join(src, "LICENSE-MICROSOFT-VC-RUNTIME.txt"));
  const result = pack();
  expect(result.status).not.toBe(0);
  expect(result.stderr.toString()).toContain("LICENSE-MICROSOFT-VC-RUNTIME.txt");
}));
