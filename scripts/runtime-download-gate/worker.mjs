// The sole public /llama/* route. Never fetch() the public R2 hostname:
 // use the binding directly, so origin/cache fallback cannot bypass assent.
const HEADER = "X-Code-Dweller-Runtime-Terms-Accepted";
const lanes = "(?:cuda|cpu|vulkan|sycl|rocm)";
const versioned = new RegExp("^llama/("+lanes+")/([a-z]+-[a-f0-9]{12})/(.+)$");
const legacyPublic = /^(?:LICENSE(?:[.-][A-Za-z0-9_.-]+)?|NOTICE-[A-Za-z0-9_.-]+|THIRD-PARTY-RUNTIME-NOTICES\.txt|manifest\.json)$/;
// Only identified MIT/LLVM files from old bundles stay public. Unreviewed
// vendor binaries and unknown paths fail closed; do not apply new terms to old versions.
const legacyMit = /^(?:llama(?:-server(?:-impl)?|-fit-params(?:-impl)?|-calibrate-context|-common)?\.(?:dll|exe)|ggml(?:-base|-cpu(?:-[a-z0-9]+)?|-cuda|-vulkan|-sycl|-hip)?\.dll|mtmd\.dll|libomp\.dll|(?:placement-management|context-calibration)\.json)$/;
function reply(status, message, extra={}) {
  return new Response(message,{status,headers:{"Content-Type":"text/plain; charset=utf-8","Cache-Control":"no-store","X-Content-Type-Options":"nosniff",...extra}});
}
function allowedKey(key) {
  return key.startsWith("llama/") && !key.includes("%") && !key.includes("\\") && key.split("/").every(p=>p!==""&&p!=="."&&p!=="..");
}
export function makeHandler(catalog) {
  const assets=new Map();
  for (const [id,entry] of Object.entries(catalog)) {
    for (const key of entry.publicKeys) { if (assets.has(key)) throw Error("duplicate asset"); assets.set(key,{id,public:true}); }
    for (const key of entry.protectedKeys) { if (assets.has(key)) throw Error("duplicate asset"); assets.set(key,{id,public:false}); }
  }
  return async function handle(request, env) {
    const url=new URL(request.url), key=url.pathname.slice(1);
    if (!allowedKey(key)) return reply(404,"Not found");
    if (!["GET","HEAD"].includes(request.method)) return reply(405,"Method not allowed",{Allow:"GET, HEAD"});
    const match=versioned.exec(key);
    const id=match?match[1]+"/"+match[2]:null;
    const entry=id?catalog[id]:null;
    if (id && match[3]==="terms.json") {
      if (!entry) return reply(404,"This runtime version has no approved download agreement.");
      return new Response(request.method==="HEAD"?null:entry.body,{headers:{"Content-Type":"application/json; charset=utf-8","Cache-Control":"no-store","X-Content-Type-Options":"nosniff"}});
    }
    const asset=assets.get(key);
    // Live and versioned manifests and the original notices are always public.
    // Legacy MIT files may be fetched without acceptance; never authorize
    // unknown vendor files based on an extension, user-agent, or a query token.
    const leaf=key.split("/").at(-1);
    const publicManifest = leaf === "manifest.json";
    const legacySplit = /^(.+)\.part[0-9]+$/.exec(leaf);
    const legacyOpen = !entry && (legacyPublic.test(leaf) || (!key.includes("/parts/") && legacyMit.test(leaf)) ||
      (key.includes("/parts/") && legacySplit && legacyMit.test(legacySplit[1])));
    const knownPublic=asset?.public===true || publicManifest || legacyOpen;
    if (!knownPublic) {
      if (!asset || !entry || asset.id!==id) return reply(403,"This runtime artifact is not approved for direct vendor-binary distribution. Update Code Dweller to an available approved runtime.");
      if (request.headers.get(HEADER)!==entry.digest) return reply(403,"Review the exact runtime download agreement at /llama/"+id+"/terms.json and explicitly accept it through the Code Dweller runtime installer.",{"Link":"</llama/"+id+"/terms.json>; rel=\"terms-of-service\""});
    }
    // No query-based or public-cache grant. A range is authorized exactly as a GET.
    const range=request.headers.get("Range");
    if (range && !/^bytes=(?:\d+-\d*|-\d+)$/.test(range)) return reply(416,"Only a single byte range is supported");
    let object;
    try {object=request.method==="HEAD"?await env.RUNTIME_BUCKET.head(key):await env.RUNTIME_BUCKET.get(key,range?{range:request.headers}:{});}
    catch {return reply(502,"Runtime storage unavailable");}
    if (!object) return reply(404,"Not found");
    const headers=new Headers();
    object.writeHttpMetadata?.(headers);
    headers.set("Cache-Control","no-store");
    headers.set("X-Content-Type-Options","nosniff");
    headers.set("Accept-Ranges","bytes");
    if (object.httpEtag) headers.set("ETag",object.httpEtag);
    if (request.method==="GET" && range && object.range && "offset" in object.range && "length" in object.range) {
      const {offset,length}=object.range;
      headers.set("Content-Range","bytes "+offset+"-"+(offset+length-1)+"/"+object.size);
      headers.set("Content-Length",String(length));
      return new Response(object.body,{status:206,headers});
    }
    headers.set("Content-Length",String(object.size));
    return new Response(request.method==="HEAD"?null:object.body,{status:200,headers});
  };
}
