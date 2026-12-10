import { describe, expect, test } from "bun:test";
import { assertRuntimeNotices, requiredRuntimeNotices, validateRuntimeLicenseLock } from "../scripts/runtime-license-policy.mjs";
import { LANES, LOCK, verifyPublishedRuntime } from "../scripts/verify-published-llama-runtime.mjs";

const paths = {
  cuda: ["cudart64_13.dll", "cublas64_13.dll", "cublasLt64_13.dll", "vcomp140.dll"],
  cpu: ["msvcp140.dll", "libomp.dll"],
  vulkan: ["vcruntime140_1.dll"],
  sycl: ["dnnl.dll", "tbb12.dll", "libhwloc-15.dll", "umf.dll", "tcm.dll", "ur_loader_shared.dll", "ze_loader.dll", "mkl_core.3.dll"],
  rocm: ["amdhip64_7.dll", "amd_comgr.dll", "rocm_kpack.dll", "hipblas.dll", "rocblas.dll", "libhipblaslt.dll", "rocsolver.dll", "origami.dll", ".kpack/blas_lib_gfx1100.kpack"],
};

describe("runtime vendor license inventory", () => {
  test("requires MIT and scoped component notice even for CPU-only", () => {
    expect(() => assertRuntimeNotices("cpu", ["ggml-cpu-x64.dll"])).toThrow(/LICENSE.llama.cpp.txt/);
    expect(() => assertRuntimeNotices("cpu", ["LICENSE.llama.cpp.txt"])).toThrow(/THIRD-PARTY-RUNTIME-NOTICES/);
  });
  test("requires every applicable notice on every lane, not only CUDA b12815", () => {
    for (const lane of LANES) {
      const names = paths[lane];
      const required = requiredRuntimeNotices(lane, names);
      expect(required).toContain("LICENSE.llama.cpp.txt");
      expect(required).toContain("THIRD-PARTY-RUNTIME-NOTICES.txt");
      const complete = [...names, ...required];
      expect(() => assertRuntimeNotices(lane, complete)).not.toThrow();
      for (const name of required) expect(() => assertRuntimeNotices(lane, complete.filter((item) => item !== name))).toThrow(/license notices missing/);
    }
    expect(requiredRuntimeNotices("rocm", paths.rocm)).toContain("LICENSE-AMD-HIPBLASLT.txt");
    expect(requiredRuntimeNotices("sycl", paths.sycl)).toContain("LICENSE-LEVEL-ZERO.txt");
  });
  test("blocks incomplete real legacy inventories before fetching artifacts", async () => {
    const lock = structuredClone(LOCK);
    // Normalize source pins only in this test to isolate license policy from parity.
    const { upstreamTag, upstreamCommit, sourceArchitectureSha256, sourceArchitectureCount } = lock.lanes.cuda;
    for (const lane of LANES) Object.assign(lock.lanes[lane], { upstreamTag, upstreamCommit, sourceArchitectureSha256, sourceArchitectureCount });
    lock.lanes.cuda.files = lock.lanes.cuda.files.filter((file) => !file.path.endsWith("THIRD-PARTY-RUNTIME-NOTICES.txt"));
    expect(() => validateRuntimeLicenseLock(lock)).toThrow(/runtime license inventory incomplete/);
    let fetched = false;
    await expect(verifyPublishedRuntime({ lock, fetchImpl: async () => { fetched = true; throw Error("network not expected"); } })).rejects.toThrow(/runtime license inventory incomplete/);
    expect(fetched).toBe(false);
  });
  test("notice files must have a nonempty pinned size and digest at the actual installed path", () => {
    const lock = structuredClone(LOCK);
    for (const lane of LANES) {
      const names = paths[lane];
      lock.lanes[lane].files = [...names, ...requiredRuntimeNotices(lane, names)].map((name) => ({ path: name === "LICENSE.llama.cpp.txt" ? name : `llama/${lane}/${name}`, bytes: 16, sha256: "a".repeat(64) }));
    }
    expect(() => validateRuntimeLicenseLock(lock)).not.toThrow();
    const file = lock.lanes.sycl.files.find((item) => item.path.endsWith("LICENSE-INTEL-ONEMKL.txt"));
    file.bytes = 0;
    expect(() => validateRuntimeLicenseLock(lock)).toThrow(/unpinned or empty license notice/);
  });
});
