import { describe, expect, test } from "bun:test";
import { createHash } from "node:crypto";
import { LANES, LOCK, ORIGIN, verifyPinnedManifest, verifyPublishedRuntime } from
  "../scripts/verify-published-llama-runtime.mjs";

// Local contract tests. Never fetch, rebuild or re-hash a published binary.
function fixture(lane: string) {
  const pin = structuredClone(LOCK);
  const published = pin.lanes[lane];
  const prefix = "llama/" + lane + "/";
  const files = published.files.map((file: { path: string; sha256: string }) => ({
    dest: file.path,
    sha256: file.sha256,
    url: ORIGIN + "/llama/" + lane + "/" + published.version + "/" +
      (file.path.startsWith(prefix) ? file.path.slice(prefix.length) : file.path),
  }));
  const manifest = {
    component: "llama-runtime", lane, identityScheme: "artifact-v2",
    upstreamTag: "v0.8.0", upstreamCommit: pin.upstreamCommit,
    version: published.version, files,
  };
  const serialize = () => Buffer.from(JSON.stringify(manifest), "utf8");
  published.manifestSha256 = createHash("sha256").update(serialize()).digest("hex");
  return { pin, manifest, serialize };
}

describe("published v0.8.0 runtime verifier (offline)", () => {
  test("all five release locks have complete, distinct published identities", () => {
    expect(LOCK.upstreamCommit).toBe("8642541b255bfb5dc39cd351a178be09013a55d6");
    expect(Object.keys(LOCK.lanes).sort()).toEqual([...LANES].sort());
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

  test("release gate reads five manifests only: never HEADs or GETs binaries", async () => {
    const examples = new Map(LANES.map((lane) => [lane, fixture(lane)]));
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
