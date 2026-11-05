import { expect, test } from "vitest";
import { manualRowsOf } from "./CustomProviderEditor";
import type { FrontierProviderCard } from "../../ipc/frontier";

test("discovered NVIDIA reasoning does not become an editable manual override", () => {
  const discovered = { id: "google/diffusiongemma-26b-a4b-it", reasoning: { mode: "thinking-toggle" }, capabilities: null };
  const manual = { id: "manual/model", reasoning: { mode: "none" }, capabilities: { vision: false, tools: true } };
  expect(manualRowsOf({ models: [discovered, manual] } as FrontierProviderCard)).toEqual([manual]);
});
