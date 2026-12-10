import { test, expect, describe } from "bun:test";
import { createHash } from "node:crypto";
import { makeHandler } from "../scripts/runtime-download-gate/worker.mjs";
import { HEADER } from "../scripts/runtime-download-gate/policy.mjs";

const base="https://dl.agenticcaveman.com/";
const id="cuda/cuda-0123456789ab";
const prefix="llama/"+id+"/";
const protectedKey=prefix+"cudart64_13.dll";
const partKey=prefix+"parts/cublasLt64_13.dll.part0";
const noticeKey=prefix+"LICENSE-NVIDIA-CUDA";
const publicKey=prefix+"llama-server.exe";
const body=JSON.stringify({schema:1,version:id.split("/")[1],agreement:"fixture"});
const digest=createHash("sha256").update(body).digest("hex");
const otherId="sycl/sycl-aaaaaaaaaaaa";
const otherKey="llama/"+otherId+"/sycl9.dll";
const otherBody=JSON.stringify({schema:1,version:otherId.split("/")[1],agreement:"different"});
const otherDigest=createHash("sha256").update(otherBody).digest("hex");
const handle=makeHandler({
  [id]:{body,digest,protectedKeys:[protectedKey,partKey],publicKeys:[noticeKey,publicKey]},
  [otherId]:{body:otherBody,digest:otherDigest,protectedKeys:[otherKey],publicKeys:[]},
});
function fixture(){
  const calls:string[]=[];
  const bytes=new Uint8Array([1,2,3,4]);
  const env={RUNTIME_BUCKET:{
    head:async (key:string)=>{calls.push("HEAD "+key);return {size:4,httpEtag:'"x"'};},
    get:async (key:string,options:{range?:Headers})=>{
      calls.push("GET "+key);
      return options.range?{size:4,body:bytes.slice(0,1),range:{offset:0,length:1},httpEtag:'"x"'}:
        {size:4,body:bytes,httpEtag:'"x"'};
    },
  }};
  const request=(key:string,method="GET",headers:Record<string,string>={})=>handle(new Request(base+key,{method,headers}),env);
  return {calls,request};
}
describe("version-scoped runtime download agreement",()=>{
  test("anonymous HEAD, GET and byte ranges fail before any storage read",async()=>{
    const {calls,request}=fixture();
    for(const key of [protectedKey,partKey,otherKey]) {
      expect((await request(key)).status).toBe(403);
      expect((await request(key,"HEAD")).status).toBe(403);
      expect((await request(key,"GET",{Range:"bytes=0-0"})).status).toBe(403);
    }
    expect(calls).toEqual([]);
  });
  test("the exact agreement digest grants access to both normal and split files",async()=>{
    const {request}=fixture();
    for(const key of [protectedKey,partKey]) {
      const headers={[HEADER]:digest};
      const response=await request(key,"GET",headers);
      expect(response.status).toBe(200);
      expect(response.headers.get("Cache-Control")).toBe("no-store");
      expect([...new Uint8Array(await response.arrayBuffer())]).toEqual([1,2,3,4]);
      const head=await request(key,"HEAD",headers);
      expect(head.status).toBe(200);
      expect(await head.text()).toBe("");
      const range=await request(key,"GET",{...headers,Range:"bytes=0-0"});
      expect(range.status).toBe(206);
      expect(range.headers.get("Content-Range")).toBe("bytes 0-0/4");
      expect([...new Uint8Array(await range.arrayBuffer())]).toEqual([1]);
      expect((await request(key)).status).toBe(403);
    }
  });
  test("user-agent, query strings, stale digest and other-lane agreement are not acceptance",async()=>{
    const {request,calls}=fixture();
    for(const [key,headers] of [
      [protectedKey,{"User-Agent":"Code Dweller"}],
      [protectedKey+"?"+HEADER+"="+digest,{}],
      [protectedKey,{[HEADER]:otherDigest}],
      [otherKey,{[HEADER]:digest}],
      [protectedKey,{[HEADER]:"a".repeat(64)}],
    ] as [string,Record<string,string>][]) expect((await request(key,"GET",headers)).status).toBe(403);
    expect(calls).toEqual([]);
  });
  test("notices, terms, live manifest and independent binaries are public",async()=>{
    const {request,calls}=fixture();
    expect(await (await request(prefix+"terms.json")).text()).toBe(body);
    expect(calls).toEqual([]);
    for(const key of [noticeKey,publicKey,"llama/cuda/manifest.json",prefix+"manifest.json","llama/cuda/old/parts/ggml-cuda.dll.part0"])
      expect((await request(key)).status).toBe(200);
  });
  test("unreviewed legacy vendor artifacts and unknown objects fail closed",async()=>{
    const {request,calls}=fixture();
    for(const key of [
      "llama/cuda/cuda-051c363af12e/cudart64_13.dll",
      "llama/cuda/cuda-051c363af12e/parts/cublasLt64_13.dll.part0",
      "llama/cuda13/cudart64_13.dll",
      "llama/cublas64_13.dll",
      prefix+"unexpected.dll",
      prefix+"ggml-hip.dll",
      "llama/rocm/old/msvcp140.dll",
    ]) expect((await request(key,"GET",{[HEADER]:digest})).status).toBe(403);
    expect(calls).toEqual([]);
  });
  test("unrelated application updater route is not served and storage failures never fall through",async()=>{
    const {request,calls}=fixture();
    expect((await request("code-dweller/updates/stable/latest.json")).status).toBe(404);
    expect((await request(protectedKey,"POST",{[HEADER]:digest})).status).toBe(405);
    expect((await request(protectedKey,"GET",{[HEADER]:digest,Range:"bytes=0-1,3-4"})).status).toBe(416);
    expect(calls).toEqual([]);
    const badEnv={RUNTIME_BUCKET:{get:async()=>{throw Error("unavailable")}}};
    expect((await handle(new Request(base+protectedKey,{headers:{[HEADER]:digest}}),badEnv)).status).toBe(502);
  });
});
