import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { advancedSettingSections, localMccLayoutSections, resolveKvContext, SPEC_TYPE_OPTIONS } from "../src/components/modelControlSettings";

describe("local MCC settings layout contract", () => {
  test("includes a real context slider and omits runtime benchmark", () => {
    expect(localMccLayoutSections).toContain("context-window");
    expect(localMccLayoutSections).toContain("advanced-settings");
    expect(localMccLayoutSections).not.toContain("runtime-benchmark");
  });

  test("advanced settings expose launch profile keys, not decorative controls", () => {
    const keys = advancedSettingSections.flatMap((section) => section.settings.map((setting) => setting.profileKey));

    expect(keys).toEqual([
      "parallel",
      "specType",
      "specDraftNMax",
      "batchSize",
      "ubatchSize",
      "threads",
      "seed",
      "embeddingMode",
      "mmap",
      "mlock",
    ]);
  });

  test("speculative settings expose the draft modes plus draft-free ngram-mod", () => {
    // ngram-mod is the one entry that proposes from the context's own ngrams,
    // so it is selectable without a draft model and is tuned by the
    // --spec-ngram-mod-* window instead of --spec-draft-n-max.
    expect(SPEC_TYPE_OPTIONS).toEqual([
      "disabled",
      "draft-simple",
      "draft-mtp",
      "draft-dflash",
      "draft-dspark",
      "ngram-mod",
    ]);
  });

  test("local runtime distinguishes server ejection from per-session unbinding", () => {
    const source = readFileSync(new URL("../src/components/ModelControlCenter.tsx", import.meta.url), "utf8");
    expect(source).toContain('title="Local Servers"');
    expect(source).toContain("Eject");
    expect(source).toContain("Force Eject");
    expect(source).toContain("data-local-server-owner-count");
  });

  test("capacity state exposes a stable server identity and owner list", () => {
    const source = readFileSync(new URL("../src/ipc/modelControl.ts", import.meta.url), "utf8");
    expect(source).toContain("localServers: LocalServerStatus[]");
    expect(source).toContain("activeOwners: LocalServerOwner[]");
    expect(source).toContain('ejectServer: "eject_server"');
  });

  test("KV settings compute a shared total or equal reserved slots", () => {
    expect(resolveKvContext({ kvMode: "unified", ctxSize: 16_384, parallel: 4 })).toEqual({
      mode: "unified",
      parallel: 4,
      totalContext: 16_384,
    });
    expect(resolveKvContext({ kvMode: "reserved", contextPerSlot: 4096, parallel: 3 })).toEqual({
      mode: "reserved",
      parallel: 3,
      contextPerSlot: 4096,
      totalContext: 12_288,
    });
  });

  test("MCC Local keeps KV controls beside parallel and offers reload wording", () => {
    const source = readFileSync(new URL("../src/components/ModelControlCenter.tsx", import.meta.url), "utf8");
    expect(source).toContain("KV cache mode");
    expect(source).toContain("Context per slot");
    expect(source).toContain("Reload Model");
  });

  test("subscription re-authorization keeps an explicit disconnect escape hatch", () => {
    const source = readFileSync(new URL("../src/components/ModelControlCenter.tsx", import.meta.url), "utf8");
    expect(source).toContain("subscriptionNeedsReauth && !subscriptionPending && !connected");
    expect(source).toContain('data-subscription-reauthorize="true"');
    expect(source).toContain('data-subscription-disconnect="true"');
    expect(source).toContain("Re-authorize");
    expect(source).toContain("Disconnect");
  });
});
