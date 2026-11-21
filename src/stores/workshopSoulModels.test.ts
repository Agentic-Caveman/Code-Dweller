import { beforeEach, expect, mock, test } from "bun:test";
import type { SoulModelPreference, SoulView } from "../ipc/souls";

const soul = (id: string): SoulView => ({
  id, displayName: id, description: "A Soul", promptFile: `${id}.md`, promptExists: true,
  tags: [], tools: [], permittedTools: [], memoryAccess: false, enabled: true,
  canonical: false, structural: false, activeVersion: "default", activeVersionName: "Default",
  modelPreferences: [],
});

const pref: SoulModelPreference = {
  modelBinding: { kind: "frontier", providerId: "openai", modelId: "gpt-6", contextMax: 128_000 },
  reasoningEffort: "high",
};

const backup: SoulModelPreference = {
  modelBinding: { kind: "frontier", providerId: "anthropic", modelId: "sonnet", contextMax: 200_000 },
  reasoningEffort: "low",
};
const commands: Array<{ id: string; preferences: SoulModelPreference[] }> = [];
let fail = false;
let pendingResolve: ((value: SoulView) => void) | null = null;

const actualSouls = await import("../ipc/souls");
mock.module("../ipc/souls", () => ({
  ...actualSouls,
  soulSetModelPreferences: async (id: string, preferences: SoulModelPreference[]) => {
    commands.push({ id, preferences });
    if (fail) throw new Error("Soul model preferences persistence failed");
    if (pendingResolve !== null) throw new Error("parallel command was sent");
    return new Promise<SoulView>((resolve) => { pendingResolve = resolve; });
  },
}));

const { useWorkshopStore } = await import("./workshopStore");

beforeEach(() => {
  commands.length = 0;
  fail = false;
  pendingResolve = null;
  useWorkshopStore.setState({
    souls: [soul("CAVEMAN"), soul("CODING")],
    soulModelBusy: {}, soulModelErrors: {},
  });
});

test("Ranked Soul preferences are shown only after backend returns authoritative SoulView", async () => {
  const request = useWorkshopStore.getState().setSoulModelPreferences("CODING", [pref, backup]);
  expect(useWorkshopStore.getState().soulModelBusy.CODING).toBe(true);
  expect(useWorkshopStore.getState().souls[1].modelPreferences).toEqual([]);
  expect(commands).toEqual([{ id: "CODING", preferences: [pref, backup] }]);
  expect(await useWorkshopStore.getState().setSoulModelPreferences("CODING", [])).toBe(false);
  expect(commands).toHaveLength(1);
  pendingResolve?.({ ...soul("CODING"), modelPreferences: [pref, backup] });
  expect(await request).toBe(true);
  expect(useWorkshopStore.getState().souls[1].modelPreferences).toEqual([pref, backup]);
  expect(useWorkshopStore.getState().souls[0].modelPreferences).toEqual([]);
  expect(useWorkshopStore.getState().soulModelBusy.CODING).toBe(false);
});

test("Failed Soul ranked-list save retains original order and surfaces card-local error", async () => {
  useWorkshopStore.setState({ souls: [soul("CAVEMAN"), { ...soul("CODING"), modelPreferences: [pref, backup] }] });
  fail = true;
  expect(await useWorkshopStore.getState().setSoulModelPreferences("CODING", [backup, pref])).toBe(false);
  expect(commands[0]).toEqual({ id: "CODING", preferences: [backup, pref] });
  expect(useWorkshopStore.getState().souls[1].modelPreferences).toEqual([pref, backup]);
  expect(useWorkshopStore.getState().soulModelErrors.CODING).toContain("persistence failed");
  expect(useWorkshopStore.getState().soulModelBusy.CODING).toBe(false);
});

test("Clearing all Soul model preferences sends [] and accepts backend-confirmed removal", async () => {
  useWorkshopStore.setState({ souls: [soul("CAVEMAN"), { ...soul("CODING"), modelPreferences: [pref, backup] }] });
  const request = useWorkshopStore.getState().setSoulModelPreferences("CODING", []);
  expect(commands[0]).toEqual({ id: "CODING", preferences: [] });
  expect(useWorkshopStore.getState().souls[1].modelPreferences).toEqual([pref, backup]);
  pendingResolve?.(soul("CODING"));
  expect(await request).toBe(true);
  expect(useWorkshopStore.getState().souls[1].modelPreferences).toEqual([]);
});
