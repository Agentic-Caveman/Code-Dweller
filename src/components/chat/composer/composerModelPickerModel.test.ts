import { describe, expect, test } from "bun:test";
import {
  favoriteModels,
  groupFrontierProviders,
  orderLocalModels,
  sortPickerModels,
  type PickerModel,
} from "./composerModelPickerModel";

const priced = (input: number, output: number) => ({
  inputPerMillion: input,
  outputPerMillion: output,
  pricingSource: "test",
  pricingFetchedAt: "2026-01-01",
  pricingVerified: true,
  pricingProvider: "test",
});

const model = (overrides: Partial<PickerModel>): PickerModel => ({
  key: "local:local:one",
  modelId: "one",
  label: "One",
  kind: "local",
  providerId: "local",
  providerLabel: "Local",
  logoKey: "local",
  favorite: false,
  availability: "available",
  loadedServerIds: [],
  activeSessionCount: 0,
  capabilities: {},
  contextMax: 4096,
  ...overrides,
});

describe("composer model picker view model", () => {
  test("pins favorites across local and frontier kinds", () => {
    const result = favoriteModels([
      model({ key: "local:local:a", label: "A", favorite: false }),
      model({ key: "frontier:openai:b", label: "B", kind: "frontier", providerId: "openai", favorite: true }),
      model({ key: "local:local:c", label: "C", favorite: true }),
    ]);
    expect(result.map((entry) => entry.label)).toEqual(["B", "C"]);
  });

  test("orders loaded local models before unloaded library models", () => {
    const result = orderLocalModels([
      model({ key: "local:local:unloaded", label: "Unloaded" }),
      model({ key: "local:local:loaded", label: "Loaded", loadedServerIds: ["local-1"] }),
    ]);
    expect(result.map((entry) => entry.label)).toEqual(["Loaded", "Unloaded"]);
  });

  test("price sorts cheapest first and keeps unpriced models out of the cheap end", () => {
    const result = sortPickerModels(
      [
        model({ key: "a", label: "Expensive", pricing: priced(10, 30) }),
        model({ key: "b", label: "Unpriced" }),
        model({ key: "c", label: "Cheap", pricing: priced(0.1, 0.3) }),
        model({ key: "d", label: "Free", pricing: priced(0, 0) }),
      ],
      "price",
    );
    // No published pricing is not the same fact as free, so it must never
    // outrank a model that is actually free.
    expect(result.map((entry) => entry.label)).toEqual(["Free", "Cheap", "Expensive", "Unpriced"]);
  });

  test("free surfaces zero-cost models and treats unpriced as not known to be free", () => {
    const result = sortPickerModels(
      [
        model({ key: "a", label: "Paid", pricing: priced(1, 2) }),
        model({ key: "b", label: "Unpriced" }),
        model({ key: "c", label: "Free", pricing: priced(0, 0) }),
      ],
      "free",
    );
    expect(result[0].label).toBe("Free");
    expect(result.map((entry) => entry.label)).toEqual(["Free", "Paid", "Unpriced"]);
  });

  test("newest follows OpenRouter's own hosting date, not the lab's release date", () => {
    // A model the lab shipped long ago can be listed by OpenRouter yesterday.
    // "Newest" answers "what is new here", which needs no table to maintain.
    const result = sortPickerModels(
      [
        model({ key: "a", label: "Old lab, new listing", declaredReleaseAt: 1_600_000_000, hostedAt: 1_700_000_000 }),
        model({ key: "b", label: "New lab, old listing", declaredReleaseAt: 1_700_000_000, hostedAt: 1_600_000_000 }),
      ],
      "newest",
    );
    expect(result.map((entry) => entry.label)).toEqual(["Old lab, new listing", "New lab, old listing"]);

    const byRelease = sortPickerModels(
      [
        model({ key: "a", label: "Old lab, new listing", declaredReleaseAt: 1_600_000_000, hostedAt: 1_700_000_000 }),
        model({ key: "b", label: "New lab, old listing", declaredReleaseAt: 1_700_000_000, hostedAt: 1_600_000_000 }),
      ],
      "release",
    );
    expect(byRelease.map((entry) => entry.label)).toEqual(["New lab, old listing", "Old lab, new listing"]);
  });

  test("release date orders newest first and leaves undated models last", () => {
    const result = sortPickerModels(
      [
        model({ key: "a", label: "Undated" }),
        model({ key: "b", label: "Older", declaredReleaseAt: 1_600_000_000 }),
        model({ key: "c", label: "Newer", declaredReleaseAt: 1_700_000_000 }),
        model({ key: "d", label: "Also undated" }),
      ],
      "release",
    );
    // Undated means the table does not know the model, not that it is old.
    expect(result.map((entry) => entry.label)).toEqual(["Newer", "Older", "Also undated", "Undated"]);
  });

  test("every provider list is release-ordered, and only OpenRouter takes a sort mode", () => {
    // Named so the two orderings disagree: alphabetically Alpha precedes Zulu,
    // but Zulu is the newer release.
    const rows = (providerId: string, providerLabel: string) => [
      model({ key: `${providerId}:zulu`, kind: "frontier", providerId, providerLabel, label: "Zulu", declaredReleaseAt: 2 }),
      model({ key: `${providerId}:alpha`, kind: "frontier", providerId, providerLabel, label: "Alpha", declaredReleaseAt: 1 }),
    ];
    const groups = groupFrontierProviders(
      [...rows("openrouter", "OpenRouter"), ...rows("anthropic", "Anthropic")],
      "alphabetical",
    );
    const openrouter = groups.find((group) => group.providerId === "openrouter");
    const anthropic = groups.find((group) => group.providerId === "anthropic");
    // OpenRouter honours the chosen mode.
    expect(openrouter?.models.map((entry) => entry.label)).toEqual(["Alpha", "Zulu"]);
    // Every other provider ignores it and stays on release order.
    expect(anthropic?.models.map((entry) => entry.label)).toEqual(["Zulu", "Alpha"]);
  });

  test("groups frontier models by provider before revealing provider models", () => {
    const groups = groupFrontierProviders([
      model({ key: "frontier:openai:a", kind: "frontier", providerId: "openai", providerLabel: "OpenAI", label: "A" }),
      model({ key: "subscription:chatgpt:b", kind: "subscription", providerId: "chatgpt", providerLabel: "ChatGPT Subscription", label: "B" }),
    ]);
    expect(groups.map((group) => group.providerId)).toEqual(["chatgpt", "openai"]);
    expect(groups.find((group) => group.providerId === "openai")?.models[0].label).toBe("A");
  });
});
