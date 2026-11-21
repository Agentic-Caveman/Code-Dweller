import { describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";

const source = readFileSync(new URL("../src/components/ModelControlCenter.tsx", import.meta.url), "utf8");

describe("Frontier connected subscription model refresh", () => {
  test("reuses the built-in refresh control and routes subscriptions through a forced catalog refresh", () => {
    expect(source).toContain("data-frontier-refresh-models={provider.id}");
    expect(source).toContain("data-subscription-refresh-models={provider.id}");
    expect(source).toContain("await useSubscriptionStore.getState().refreshModels({ force: true, providerId: provider.id });");
    expect(source).toContain("await refreshProviderModels(provider.id);");
  });

  test("refresh is visible only on authenticated idle subscriptions and reports the live catalog size", () => {
    expect(source).toContain("isSubscription && connected && !subscriptionPending && !subscriptionNeedsReauth && (");
    expect(source).toContain("disabled={busy || refreshingModels}");
    expect(source).toContain("subscriptionModelsHydrated ? subscriptionModels?.length ?? 0");
  });
});
