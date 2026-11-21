import TestRenderer, { act } from "react-test-renderer";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { ComposerModelPicker } from "./ComposerModelPicker";
import type { CanonicalModel } from "../../models/modelCatalog";

// Portals cannot be mounted by react-test-renderer. Keep the picker's menu in
// the test tree and supply only the document methods its outside-click hook
// needs; the test exercises the actual component state and click callbacks.
vi.mock("react-dom", async (original) => ({
  ...await original<typeof import("react-dom")>(),
  createPortal: (children: React.ReactNode) => children,
}));

const model: CanonicalModel = {
  key: "subscription:chatgpt:gpt-6.2-sol",
  modelId: "gpt-6.2-sol",
  label: "GPT-6.2-Sol",
  kind: "subscription",
  providerId: "chatgpt",
  providerLabel: "ChatGPT Subscription",
  logoKey: "openai",
  favorite: true,
  availability: "available",
  loadedServerIds: [],
  activeSessionCount: 0,
  capabilities: {},
  contextMax: 128_000,
};

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("document", {
    addEventListener: vi.fn(),
    removeEventListener: vi.fn(),
    body: {},
  });
});
afterEach(() => vi.unstubAllGlobals());

test("Favorites, Local, and Frontier each collapse on a second click", async () => {
  let renderer!: TestRenderer.ReactTestRenderer;
  await act(async () => {
    renderer = TestRenderer.create(
      <ComposerModelPicker models={[model]} open onToggle={vi.fn()} onClose={vi.fn()}
        onSelect={vi.fn()} onToggleFavorite={vi.fn()} />,
    );
  });
  const section = (id: string) => renderer.root.findByProps({ "data-model-picker-section": id });
  const expectOpen = (expected: string | null) => {
    for (const name of ["favorites", "local", "frontier"]) {
      expect(section(name).props["aria-expanded"]).toBe(expected === name);
    }
  };
  expectOpen("favorites");
  await act(async () => section("favorites").props.onClick());
  expectOpen(null);
  await act(async () => section("local").props.onClick());
  expectOpen("local");
  await act(async () => section("local").props.onClick());
  expectOpen(null);
  await act(async () => section("frontier").props.onClick());
  expectOpen("frontier");
  await act(async () => section("frontier").props.onClick());
  expectOpen(null);
  // Switching sections still closes the previous one, as before.
  await act(async () => section("favorites").props.onClick());
  await act(async () => section("frontier").props.onClick());
  expectOpen("frontier");
  await act(async () => renderer.unmount());
});
