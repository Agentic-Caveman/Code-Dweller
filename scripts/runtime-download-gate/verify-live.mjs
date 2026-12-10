// Verify actual CDN enforcement; never treat a local fixture as a live pass.
import { createHash } from "node:crypto";
import { LOCK, ORIGIN, LANES } from "../verify-published-llama-runtime.mjs";
import { buildCatalog, HEADER } from "./policy.mjs";
const sha = bytes => createHash("sha256").update(bytes).digest("hex");
const need = (ok,msg)=>{if(!ok)throw Error(msg);};
export async function verifyLiveDownloadGate({lock=LOCK,fetchImpl=fetch,output=console}={}) {
  const get=(url,options={})=>fetchImpl(url,{redirect:"manual",signal:AbortSignal.timeout(30000),...options,
    headers:{"User-Agent":"Mozilla/5.0 (Windows NT 10.0; Win64; x64) CodeDweller/0.1 (+deps-install)",...(options.headers??{})}});
  const manifests={};
  for(const lane of LANES) {
    const r=await get(ORIGIN+"/llama/"+lane+"/manifest.json");
    need(r.status===200,lane+": public manifest unavailable");
    manifests[lane]=Buffer.from(await r.arrayBuffer());
  }
  const catalog=buildCatalog(lock,manifests);
  for(const [id,entry] of Object.entries(catalog)) {
    const terms=await get(ORIGIN+"/llama/"+id+"/terms.json");
    need(terms.status===200,id+": public agreement unavailable");
    need(sha(Buffer.from(await terms.arrayBuffer()))===entry.digest,id+": wrong live agreement");
    // Check every proprietary object including all parts. HEAD avoids repeatedly
    // downloading multi-GB files; anonymous ranged GET proves body-path denial.
    for(const key of entry.protectedKeys) {
      const url=ORIGIN+"/"+key;
      for(const [method,headers] of [["HEAD",{}],["GET",{Range:"bytes=0-0"}],["HEAD",{[HEADER]:"0".repeat(64)}]]) {
        const r=await get(url,{method,headers});
        await r.body?.cancel();
        need(r.status===403,key+": anonymous/stale "+method+" was not denied (HTTP "+r.status+")");
      }
      const accepted=await get(url,{method:"HEAD",headers:{[HEADER]:entry.digest}});
      need(accepted.status===200 && accepted.headers.get("Cache-Control")==="no-store",key+": accepted HEAD/cache policy failed");
    }
    const key=entry.protectedKeys[0];
    const r=await get(ORIGIN+"/"+key,{headers:{[HEADER]:entry.digest,Range:"bytes=0-0"}});
    need(r.status===206 && (await r.arrayBuffer()).byteLength===1,key+": accepted range failed");
    const after=await get(ORIGIN+"/"+key,{headers:{Range:"bytes=0-0"}});
    await after.body?.cancel();
    need(after.status===403,key+": public cache bypass");
    for(const link of JSON.parse(entry.body).noticeLinks) {
      const notice=await get(link.url);
      need(notice.status===200 && sha(Buffer.from(await notice.arrayBuffer()))===link.sha256,link.name+": public notice mismatch");
    }
    output.log("PASS "+id+": "+entry.protectedKeys.length+" protected objects, exact public terms and notices");
  }
  // Confirm the previously observed bypass is closed too, not only new pins.
  for(const key of ["llama/cuda/cuda-051c363af12e/cudart64_13.dll","llama/cuda/cuda-051c363af12e/parts/cublasLt64_13.dll.part0"]) {
    const r=await get(ORIGIN+"/"+key,{headers:{Range:"bytes=0-0"}});
    await r.body?.cancel();
    need(r.status===403 || r.status===404,key+": legacy raw object accessible without acceptance");
  }
  output.log("All reviewed runtime vendor object gates and legacy bypass checks passed.");
}
if(import.meta.main) await verifyLiveDownloadGate();
