// Inventory enforcement, not a legal opinion or substitute for provenance review.
// Each staged license file must contain the actual applicable terms/notices from
// the corresponding vendor distribution; links or invented placeholders do not qualify.
export const RUNTIME_NOTICE = "THIRD-PARTY-RUNTIME-NOTICES.txt";

export function requiredRuntimeNotices(lane, names) {
  const files = new Set(names.map((name) => name.toLowerCase()));
  const has = (pattern) => [...files].some((name) => pattern.test(name));
  const required = new Set(["LICENSE.llama.cpp.txt", RUNTIME_NOTICE]);
  if (lane === "cuda" || has(/^(?:cudart|cublas)/)) {
    for (const name of ["LICENSE-NVIDIA-CUDA", "LICENSE-NVIDIA-CCCL", "LICENSE-NVIDIA-NVTX"]) required.add(name);
  }
  if (has(/^(?:msvcp140|vcruntime140|vcomp140|concrt140|vccorlib140).*\.dll$/)) required.add("LICENSE-MICROSOFT-VC-RUNTIME.txt");
  if (has(/^libomp(?:140\.x86_64)?\.dll$/)) required.add("LICENSE-LLVM-OpenMP");
  if (lane === "sycl") {
    // The oneAPI archive must retain the compiler redistributable terms and
    // notices, MKL terms and notices, and each embedded open-source component's
    // applicable terms. Do not substitute a generic oneAPI license.
    for (const name of ["LICENSE-INTEL-ONEAPI-REDIST.txt", "LICENSE-INTEL-ONEAPI-ORIGINAL.rtf", "NOTICE-INTEL-REDIST-DESIGNATION.txt", "NOTICE-INTEL-ONEAPI.txt", "LICENSE-INTEL-ONEMKL.txt", "LICENSE-INTEL-ONEMKL-ORIGINAL.rtf", "NOTICE-INTEL-ONEMKL.txt"]) required.add(name);
    for (const [pattern, name] of [
      [/^dnnl\.dll$/, "LICENSE-INTEL-ONEDNN.txt"],
      [/^tbb.*\.dll$/, "LICENSE-INTEL-ONETBB.txt"],
      [/^libhwloc.*\.dll$/, "LICENSE-HWLOC.txt"],
      [/^umf\.dll$/, "LICENSE-INTEL-UMF.txt"],
      [/^tcm.*\.dll$/, "LICENSE-INTEL-TCM.txt"],
      [/^ur_.*\.dll$/, "LICENSE-INTEL-UNIFIED-RUNTIME.txt"],
      [/^ze_loader\.dll$/, "LICENSE-LEVEL-ZERO.txt"],
    ]) if (has(pattern)) required.add(name);
  }
  if (lane === "rocm") {
    for (const [pattern, name] of [
      [/^amdhip64.*\.dll$/, "LICENSE-AMD-HIP.txt"],
      [/^amd_comgr.*\.dll$/, "LICENSE-AMD-COMGR.txt"],
      [/^rocm_kpack.*\.dll$/, "LICENSE-AMD-KPACK.txt"],
      [/^hipblas\.dll$/, "LICENSE-AMD-HIPBLAS.txt"],
      [/^rocblas\.dll$/, "LICENSE-AMD-ROCBLAS.txt"],
      [/^(?:lib)?hipblaslt\.dll$/, "LICENSE-AMD-HIPBLASLT.txt"],
      [/^rocsolver\.dll$/, "LICENSE-AMD-ROCSOLVER.txt"],
      [/^origami\.dll$/, "LICENSE-AMD-ORIGAMI.txt"],
      [/^(?:\.kpack\/|(?:hipblaslt|rocblas)\/library\/)/, "NOTICE-AMD-BLAS-KERNELS.txt"],
    ]) if (has(pattern)) required.add(name);
    if (has(/^rocm_kpack.*\.dll$/)) required.add("NOTICE-AMD-STATIC-DEPENDENCIES.txt");
  }
  return [...required].sort();
}

export function assertRuntimeNotices(lane, names) {
  const files = new Set(names);
  const missing = requiredRuntimeNotices(lane, names).filter((name) => !files.has(name));
  if (missing.length) throw new Error(`${lane}: runtime license notices missing: ${missing.join(", ")}`);
}

// Every notice is subject to the same manifest and component hash checks as DLLs.
// Validate the installed destination names, not URLs or claimed license IDs.
export function validateRuntimeLicenseLock(lock) {
  const errors = [];
  for (const lane of ["cuda", "cpu", "vulkan", "sycl", "rocm"]) {
    const files = lock.lanes[lane].files;
    const prefix = `llama/${lane}/`;
    const names = files.map((file) => file.path.startsWith(prefix) ? file.path.slice(prefix.length) : file.path);
    try {
      assertRuntimeNotices(lane, names);
      for (const name of requiredRuntimeNotices(lane, names)) {
        const path = name === "LICENSE.llama.cpp.txt" ? name : prefix + name;
        const file = files.find((item) => item.path === path);
        if (!file || !/^[a-f0-9]{64}$/.test(file.sha256) || !Number.isSafeInteger(file.bytes) || file.bytes <= 0) {
          throw new Error(`${lane}: unpinned or empty license notice ${name}`);
        }
      }
    } catch (error) { errors.push(error.message); }
  }
  if (errors.length) throw new Error("runtime license inventory incomplete: " + errors.join("; "));
}
