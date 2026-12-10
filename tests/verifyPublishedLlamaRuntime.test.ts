import { describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { requiredRuntimeNotices } from "../scripts/runtime-license-policy.mjs";
import { LANES, LOCK, ORIGIN, validateRuntimeLock, verifyPinnedManifest, verifyPublishedRuntime } from
  "../scripts/verify-published-llama-runtime.mjs";

// Local contract tests. Never fetch, rebuild or re-hash a published binary.
function fixture(lane: string, includeNotices = false) {
  const pin = structuredClone(LOCK);
  const published = pin.lanes[lane];
  const prefix = "llama/" + lane + "/";
  if (includeNotices) {
    const names = published.files.map((file: { path: string }) => file.path.startsWith(prefix) ? file.path.slice(prefix.length) : file.path);
    for (const name of requiredRuntimeNotices(lane, names)) {
      const path = name === "LICENSE.llama.cpp.txt" ? name : prefix + name;
      if (!published.files.some((file: { path: string }) => file.path === path)) {
        published.files.push({ path, bytes: 16, sha256: createHash("sha256").update("fixture-only:" + name).digest("hex") });
      }
    }
    published.componentSha256 = createHash("sha256").update([...published.files]
      .sort((a, b) => a.path < b.path ? -1 : a.path > b.path ? 1 : 0)
      .map((file) => file.path + "\n" + file.sha256 + "\n").join("")).digest("hex");
  }
  const files = published.files.map((file: { path: string; sha256: string }) => ({
    dest: file.path,
    sha256: file.sha256,
    url: ORIGIN + "/llama/" + lane + "/" + published.version + "/" +
      (file.path.startsWith(prefix) ? file.path.slice(prefix.length) : file.path),
  }));
  const manifest = {
    component: "llama-runtime", lane, identityScheme: "artifact-v2",
    upstreamTag: published.upstreamTag, upstreamCommit: published.upstreamCommit,
    version: published.version, files,
  };
  const serialize = () => Buffer.from(JSON.stringify(manifest), "utf8");
  published.manifestSha256 = createHash("sha256").update(serialize()).digest("hex");
  return { pin, manifest, serialize };
}

describe("published runtime verifier (offline)", () => {
  test("all five release locks have complete, distinct published identities", () => {
    expect(LANES.every((lane) => /^[a-f0-9]{40}$/.test(LOCK.lanes[lane].upstreamCommit))).toBe(true);
    expect(Object.keys(LOCK.lanes).sort()).toEqual([...LANES].sort());
    expect(() => validateRuntimeLock(LOCK)).not.toThrow();
    expect(LANES.every((lane) => /^[a-f0-9]{64}$/.test(LOCK.lanes[lane].manifestSha256))).toBe(true);
    expect(new Set(LANES.map((lane) => LOCK.lanes[lane].manifestSha256)).size).toBe(5);
  });

  test("accepts the exact pinned manifest but rejects changed bytes", () => {
    const { pin, manifest, serialize } = fixture("cpu");
    expect(verifyPinnedManifest(serialize(), "cpu", pin)).toHaveLength(pin.lanes.cpu.files.length);
    manifest.version = "cpu-deadbeef1234";
    expect(() => verifyPinnedManifest(serialize(), "cpu", pin))
      .toThrow(/manifest SHA-256 differs/);
  });

  test("rejects wrong-lane URLs even if the manifest checksum is repinned", () => {
    const { pin, manifest, serialize } = fixture("vulkan");
    manifest.files[0].url = manifest.files[0].url.replace("/vulkan/", "/cuda/");
    pin.lanes.vulkan.manifestSha256 = createHash("sha256").update(serialize()).digest("hex");
    expect(() => verifyPinnedManifest(serialize(), "vulkan", pin))
      .toThrow(/unpinned file URL/);
  });

  test("rejects mixed upstream tags, commits and architecture maps before contacting the network", async () => {
    for (const lane of LANES.filter((name) => name !== "cuda")) {
      for (const change of [
        { upstreamTag: "v999.0.0" },
        { upstreamCommit: "f".repeat(40) },
        { sourceArchitectureSha256: "f".repeat(64) },
        { sourceArchitectureCount: LOCK.lanes.cuda.sourceArchitectureCount + 1 },
      ]) {
        const lock = structuredClone(LOCK);
        Object.assign(lock.lanes[lane], change);
        expect(() => validateRuntimeLock(lock)).toThrow(/upstream version parity violation/);
        let fetched = false;
        await expect(verifyPublishedRuntime({ lock, fetchImpl: async () => {
          fetched = true;
          throw new Error("unexpected network request");
        } })).rejects.toThrow(/upstream version parity violation/);
        expect(fetched).toBe(false);
      }
    }
  });

  test("rejects cross-lane source substitution even with a repinned manifest hash", () => {
    const { pin, manifest, serialize } = fixture("cuda");
    manifest.upstreamTag = "v999.0.0";
    manifest.upstreamCommit = "f".repeat(40);
    pin.lanes.cuda.manifestSha256 = createHash("sha256").update(serialize()).digest("hex");
    expect(() => verifyPinnedManifest(serialize(), "cuda", pin)).toThrow(/wrong source/);
  });

  test("rejects a missing lane source pin even when verifying a different lane", () => {
    const { pin, serialize } = fixture("cuda");
    delete pin.lanes.cpu.upstreamCommit;
    expect(() => verifyPinnedManifest(serialize(), "cuda", pin)).toThrow(/incomplete five-lane release lock/);
  });

  test("release gate reads five manifests only: never HEADs or GETs binaries", async () => {
    const examples = new Map(LANES.map((lane) => [lane, fixture(lane, true)]));
    const lock = structuredClone(LOCK);
    for (const lane of LANES) lock.lanes[lane] = examples.get(lane)!.pin.lanes[lane];
    const requests: string[] = [];
    const result = await verifyPublishedRuntime({
      lock,
      fetchImpl: async (url: string) => {
        requests.push(url);
        const lane = LANES.find((name) => url === ORIGIN + "/llama/" + name + "/manifest.json");
        if (!lane) throw new Error("binary download requested by release verifier");
        return new Response(examples.get(lane)!.serialize(), { status: 200 });
      },
      output: { log() {} },
    });
    expect(result).toHaveLength(5);
    expect(requests).toEqual(LANES.map((lane) => ORIGIN + "/llama/" + lane + "/manifest.json"));
  });
});
