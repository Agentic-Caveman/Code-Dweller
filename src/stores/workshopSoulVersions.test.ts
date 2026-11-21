import { beforeEach, describe, expect, mock, test } from "bun:test";
import { readFileSync } from "node:fs";
import type { SoulView, SoulVersionsView } from "../ipc/souls";

const soul = (id: string): SoulView => ({
  id, displayName: id, description: `${id} instructions`, promptFile: `${id}.md`,
  promptExists: true, tags: [], tools: [], permittedTools: [], memoryAccess: false,
  enabled: true, canonical: id === "CAVEMAN", structural: false,
  activeVersion: "default", activeVersionName: "Default",
});

const versionsFor = (id: string, activeVersion: string): SoulVersionsView => ({
  soulId: id, activeVersion,
  versions: [{ id: "default", name: "Default" }, { id: "v2", name: "Updated voice" }],
});

let activationError = false;
let listingError = false;
const activeById = new Map<string, string>();
const activations: Array<[string, string]> = [];
const listings: string[] = [];

const actualSouls = await import("../ipc/souls");
mock.module("../ipc/souls", () => ({
  ...actualSouls,
  soulListVersions: async (id: string) => {
    listings.push(id);
    if (listingError) throw new Error("Could not read Soul versions");
    return versionsFor(id, activeById.get(id) ?? "default");
  },
  soulActivateVersion: async (id: string, version: string) => {
    activations.push([id, version]);
    if (activationError) throw new Error("Activation was rejected");
    activeById.set(id, version);
    return versionsFor(id, version);
  },
}));

const { useWorkshopStore } = await import("./workshopStore");

beforeEach(() => {
  activeById.clear();
  activations.length = 0;
  listings.length = 0;
  activationError = false;
  listingError = false;
  useWorkshopStore.setState({
    souls: [soul("CAVEMAN"), soul("BROWSER")], editor: null,
    soulVersions: {}, soulVersionBusy: {}, soulVersionErrors: {},
  });
});

describe("Soul version control on Cave Workshop cards", () => {
  test("loads version choices for a card without opening its editor", async () => {
    await useWorkshopStore.getState().loadSoulVersions("CAVEMAN");
    const state = useWorkshopStore.getState();
    expect(listings).toEqual(["CAVEMAN"]);
    expect(state.soulVersions.CAVEMAN?.versions.map((item) => item.name)).toEqual(["Default", "Updated voice"]);
    expect(state.editor).toBeNull();
  });

  test("selecting another version activates it directly and updates only that Soul card", async () => {
    await useWorkshopStore.getState().loadSoulVersions("CAVEMAN");
    expect(await useWorkshopStore.getState().activateSoulVersionFromCard("CAVEMAN", "v2")).toBe(true);

    const state = useWorkshopStore.getState();
    expect(activations).toEqual([["CAVEMAN", "v2"]]);
    expect(state.souls[0]).toMatchObject({ activeVersion: "v2", activeVersionName: "Updated voice" });
    expect(state.souls[1]).toMatchObject({ activeVersion: "default" });
    expect(state.soulVersions.CAVEMAN?.activeVersion).toBe("v2");
    expect(state.editor).toBeNull();
    expect(await state.activateSoulVersionFromCard("CAVEMAN", "v2")).toBe(true);
    expect(activations).toHaveLength(1);
  });

  test("a failure keeps the original active version and shows a card-local error", async () => {
    await useWorkshopStore.getState().loadSoulVersions("CAVEMAN");
    activationError = true;
    expect(await useWorkshopStore.getState().activateSoulVersionFromCard("CAVEMAN", "v2")).toBe(false);
    const state = useWorkshopStore.getState();
    expect(state.souls[0].activeVersion).toBe("default");
    expect(state.soulVersionBusy.CAVEMAN).toBe(false);
    expect(state.soulVersionErrors.CAVEMAN).toContain("Activation was rejected");
  });

  test("an open editor blocks an external version switch instead of risking unsaved edits", async () => {
    await useWorkshopStore.getState().loadSoulVersions("CAVEMAN");
    useWorkshopStore.setState({ editor: {
      soulId: "CAVEMAN", versions: versionsFor("CAVEMAN", "default").versions,
      activeVersion: "default", selectedVersion: "default", path: "CAVEMAN.md",
      original: "Original", draft: "Unsaved edit", loading: false, saving: false, error: null,
    } });
    expect(await useWorkshopStore.getState().activateSoulVersionFromCard("CAVEMAN", "v2")).toBe(false);
    expect(activations).toHaveLength(0);
    expect(useWorkshopStore.getState().soulVersionErrors.CAVEMAN).toContain("Close the Soul editor");
  });

  test("failure to retrieve versions disables selection and does not change the active Soul", async () => {
    listingError = true;
    await useWorkshopStore.getState().loadSoulVersions("CAVEMAN");
    expect(await useWorkshopStore.getState().activateSoulVersionFromCard("CAVEMAN", "v2")).toBe(false);
    expect(activations).toHaveLength(0);
    expect(useWorkshopStore.getState().soulVersionErrors.CAVEMAN).toContain("Could not read Soul versions");
  });

  test("Soul cards expose the shared version dropdown, independent of the editor", () => {
    const app = readFileSync("src/App.tsx", "utf8");
    const card = app.slice(app.indexOf("function SoulCard({"), app.indexOf("function WorkshopDropdown({"));
    expect(card).toContain("data-soul-card-version={soul.id}");
    expect(card).toContain("activateSoulVersionFromCard(soul.id, version)");
    expect(card).toContain("ariaLabel={`Active Soul version for ${soul.promptFile}`}");
  });
});
