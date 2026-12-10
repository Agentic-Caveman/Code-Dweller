// This is a distribution-channel agreement, not a license on Code Dweller.
// License notices and open-source files remain public. No identity or account.
import { createHash } from "node:crypto";
import { readFileSync, writeFileSync, mkdirSync } from "node:fs";
import { join } from "node:path";
import reviewed from "./reviewed-manifests.json" with { type: "json" };
import { verifyPinnedManifest, validateRuntimeLock, ORIGIN, LANES } from "../verify-published-llama-runtime.mjs";
import { validateRuntimeLicenseLock } from "../runtime-license-policy.mjs";

export const HEADER = "X-Code-Dweller-Runtime-Terms-Accepted";
const sha = value => createHash("sha256").update(value).digest("hex");
export const AGREEMENT_VERSION = "runtime-distribution-2026-12-10-v1";
const common = [
  "I request this optional Code Dweller inference runtime as part of Code Dweller, not as a standalone vendor SDK. I accept the applicable separately licensed vendor runtime terms linked below. The vendor binaries are not licensed under the AGPL or llama.cpp MIT license.",
  "For the Microsoft VC143 redistributable runtime (14.44.35112), I accept the Microsoft Visual C++ runtime terms. If I redistribute Microsoft distributable code, I will do so only within the applicable redistribution grant, preserve notices, require protective downstream terms, and not subject Microsoft code to an incompatible source-disclosure or modification obligation.",
  "These conditions apply only to the separately licensed vendor materials. Nothing here limits copying, modifying, studying, running, or redistributing Code Dweller under AGPL-3.0-only, llama.cpp under MIT, or other components under their own open-source licenses. No account, payment, identity verification, or acceptance is required to obtain the application or its source."
];
const cuda = [
  "For the NVIDIA CUDA 13.5 redistributable libraries (CUDA runtime 13.5.37 and cuBLAS 13.10.0.20), I accept the included NVIDIA CUDA Toolkit agreement to the extent applicable to these libraries. I will use the supplied redistributables with the Code Dweller runtime, not as a standalone SDK, preserve applicable notices, observe applicable license restrictions and export requirements, and redistribute them only under a separate applicable grant with terms protecting NVIDIA's rights. No restriction on independently licensed open-source code is imposed."
];
const sycl = [
  "For the Intel oneAPI compiler redistributables (2026.2), I accept the applicable Intel Developer Tools EULA, including distribution only as part of the licensed product and, for proprietary Intel redistributables, the prohibition on reverse engineering, decompilation and disassembly to the extent permitted by applicable law. I accept the applicable Intel disclaimers and limitations of liability, including the aggregate liability limitation in section 7.2, and will preserve applicable notices and protective downstream terms on any authorized redistribution.",
  "For the supplied Intel oneMKL 2026.2, oneTBB 2023.2 and Thread Composability Manager 1.6 vendor binaries, I accept their Intel Simplified Software License (October 2022), including its restrictions on modifying and reverse engineering those binaries and its notice, disclaimer and redistribution conditions. The upstream open-source projects and independently licensed oneDNN, hwloc, UMF and other open-source components retain their own rights and conditions."
];
const rocm = ["AMD ROCm 10.0 and its BLAS/kernel data retain their applicable component licenses and notices. This agreement does not add restrictions to those open-source components."];
function protectedFile(name, lane) {
  const n = name.toLowerCase();
  if (/^(?:msvcp140|vcruntime140|vcomp140|concrt140|vccorlib140).*\.dll$/.test(n)) return true;
  if (lane === "cuda" && /^(?:cudart|cublas).*\.dll$/.test(n)) return true;
  if (lane === "sycl" && /^(?:sycl\d+|libmmd|svml_dispmd|libiomp5md|ur_.*|pi_.*|libimalloc|mkl_.*|tbb12|tcm)\.dll$/.test(n)) return true;
  return false;
}
function publicFile(name, lane) {
  if (isNotice(name)) return true;
  if (/^(?:llama(?:-server(?:-impl)?|-fit-params(?:-impl)?|-calibrate-context|-common)?\.(?:dll|exe)|ggml(?:-base|-cpu(?:-[a-z0-9]+)?|-cuda|-vulkan|-sycl|-hip)?\.dll|mtmd\.dll|libomp\.dll|(?:placement-management|context-calibration)\.json)$/.test(name)) return true;
  if (lane === "sycl" && /^(?:dnnl|libhwloc-15|umf|ze_loader)\.dll$/.test(name)) return true;
  if (lane === "rocm" && (/^(?:amdhip64_7|amd_comgr|rocm_kpack|hipblas|rocblas|libhipblaslt|rocsolver|origami)\.dll$/.test(name) ||
    /^\.kpack\/blas_lib_gfx[0-9a-f]+\.kpack$/.test(name) ||
    /^(?:rocblas|hipblaslt)\/library\/(?:gfx[0-9a-f]+\/)?[A-Za-z0-9_.+-]+\.(?:hsaco|co|dat|dat\.zlib)$/.test(name))) return true;
  return false;
}
function isNotice(name) {
  return /^(?:LICENSE[.-][A-Za-z0-9_.-]+|NOTICE-[A-Za-z0-9_.-]+|THIRD-PARTY-RUNTIME-NOTICES\.txt)$/.test(name);
}
export function buildCatalog(lock, manifests) {
  validateRuntimeLock(lock); validateRuntimeLicenseLock(lock);
  const entries = {};
  for (const lane of LANES) {
    const bytes = manifests[lane];
    const groups = verifyPinnedManifest(bytes, lane, lock);
    const pin = lock.lanes[lane];
    if (reviewed.agreementVersion !== AGREEMENT_VERSION || reviewed.manifests[lane] !== pin.manifestSha256) {
      throw Error("No terms review for exact "+lane+" manifest; review the actual vendor inventory and update reviewed-manifests.json before publishing.");
    }
    const prefix = "llama/" + lane + "/" + pin.version + "/";
    const noticeLinks = [], protectedKeys = [], publicKeys = [];
    for (const group of groups) {
      const rel = group.path === "LICENSE.llama.cpp.txt" ? group.path : group.path.slice(("llama/"+lane+"/").length);
      const keys = group.objects.map(o => {
        const u = new URL(o.url);
        if (u.origin !== ORIGIN || !u.pathname.startsWith("/"+prefix) || u.search || u.hash) throw Error("gate requires exact versioned object: "+o.url);
        return u.pathname.slice(1);
      });
      if (protectedFile(rel,lane)) protectedKeys.push(...keys);
      else if (publicFile(rel,lane)) publicKeys.push(...keys);
      else throw Error("Unclassified runtime artifact: "+lane+"/"+rel);
      if (isNotice(rel)) {
        if (keys.length !== 1) throw Error("split license notice");
        noticeLinks.push({ name: rel, url: ORIGIN+"/"+keys[0], sha256:group.sha256 });
      }
    }
    if (!protectedKeys.length) throw Error("no applicable protected runtime files: "+lane);
    const agreement = [...common, ...(lane==="cuda"?cuda:lane==="sycl"?sycl:lane==="rocm"?rocm:[])].join("\n\n");
    const body = JSON.stringify({schema:1, agreementVersion:AGREEMENT_VERSION, lane, version:pin.version, manifestSha256:pin.manifestSha256, agreement, noticeLinks});
    entries[lane+"/"+pin.version] = {body, digest:sha(body), protectedKeys, publicKeys};
  }
  return entries;
}
if (import.meta.main) {
  const [lockPath, packageDir, outputDir] = process.argv.slice(2);
  if (!lockPath || !packageDir || !outputDir) throw Error("Usage: bun scripts/runtime-download-gate/policy.mjs LOCK PACKAGE_DIR OUTPUT_DIR");
  const lock=JSON.parse(readFileSync(lockPath,"utf8"));
  const manifests=Object.fromEntries(LANES.map(lane=>[lane,readFileSync(join(packageDir,lane,lane+"-manifest.json"))]));
  const entries=buildCatalog(lock,manifests);
  mkdirSync(outputDir,{recursive:true});
  writeFileSync(join(outputDir,"catalog.json"),JSON.stringify(entries));
  console.log("Verified agreement catalog:",Object.entries(entries).map(([id,e])=>({id,digest:e.digest,protected:e.protectedKeys.length,public:e.publicKeys.length})));
}
