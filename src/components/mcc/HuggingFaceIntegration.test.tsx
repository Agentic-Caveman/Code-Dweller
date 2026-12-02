import { act, createElement } from "react";
import TestRenderer from "react-test-renderer";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { HuggingFaceExplorerResult } from "../../ipc/modelControl";

const mocks = vi.hoisted(() => ({
  store: {} as Record<string, unknown>,
  state: vi.fn(), connect: vi.fn(), disconnect: vi.fn(), access: vi.fn(), manage: vi.fn(), open: vi.fn(),
}));
vi.mock("../../stores/modelControlStore", () => ({ useModelControlStore: (selector: (s: typeof mocks.store) => unknown) => selector(mocks.store) }));
vi.mock("../../ipc/huggingface", () => ({ getHuggingFaceState: mocks.state, connectHuggingFace: mocks.connect, disconnectHuggingFace: mocks.disconnect, checkHuggingFaceRepoAccess: mocks.access, openHuggingFaceIntegration: mocks.manage }));
vi.mock("@tauri-apps/plugin-opener", () => ({ openUrl: mocks.open }));
vi.mock("../ui/Dropdown", () => ({ Dropdown: () => null }));
vi.mock("../ui/MarkdownView", () => ({ MarkdownView: () => null }));
vi.mock("../model/ProviderLogo", () => ({ ProviderLogo: () => null }));
vi.mock("../../models/modelCatalog", () => ({ localLogoKey: () => "local" }));

import { HuggingFaceIntegration } from "./HuggingFaceIntegration";
import { ExplorerSection } from "./ExplorerSection";

const model: HuggingFaceExplorerResult = {
  id: "test", name: "Test model", family: "Test", provider: "example", hfOrg: "example", hfRepo: "example/model-GGUF",
  filename: "", description: "", quantization: "unknown", sizeBytes: 0, requiredVramGb: 0,
  contextWindow: 0, vision: false, tools: false, reasoning: false, fitsDetectedVram: false,
  source: "recommended", quantizations: [], downloads: 0, likes: 0,
};
const disconnected = { connected: false, stored: false, username: null, error: null };
const connected = { connected: true, stored: true, username: "fixture", error: null };
const buttonText = (node: TestRenderer.ReactTestInstance): string => node.children.map(c => typeof c === "string" ? c : buttonText(c)).join("");
let renderer: TestRenderer.ReactTestRenderer | undefined;
function button(label: string) {
  const match = renderer!.root.findAllByType("button").find(b => buttonText(b).includes(label));
  if (!match) throw new Error(`Missing button ${label}`);
  return match;
}

beforeEach(() => {
  vi.clearAllMocks();
  (globalThis as { IS_REACT_ACT_ENVIRONMENT?: boolean }).IS_REACT_ACT_ENVIRONMENT = true;
  mocks.state.mockResolvedValue(disconnected); mocks.connect.mockResolvedValue(connected);
  mocks.disconnect.mockResolvedValue(disconnected); mocks.open.mockResolvedValue(undefined);
  mocks.store = {
    explorerQuery: "", fitVramOnly: false, explorerResults: [model], explorerNextCursor: null,
    explorerSearchLoading: false, explorerSearchError: null, explorerSort: "relevance", setExplorerSort: vi.fn(),
    selectedExplorerId: model.id, selectExplorerModel: vi.fn(), searchExplorer: vi.fn(), initDownloadProgress: vi.fn(),
    downloads: {}, state: null, profile: {}, logos: {}, loadLogo: vi.fn(),
    explorerFiles: { test: [{ path: "Test-Q4_K_M.gguf", name: "Test-Q4_K_M.gguf", sizeBytes: 1000000 }] },
    explorerFileLoading: {}, explorerFileErrors: {}, explorerCards: {}, explorerCardLoading: {},
    loadGgufFiles: vi.fn(), loadModelCard: vi.fn(), startDownloads: vi.fn(), invalidateExplorerAccess: vi.fn(),
  };
});
afterEach(async () => { if (renderer) await act(async () => renderer?.unmount()); renderer = undefined; });

describe("Hugging Face repository integration", () => {
  it("connects with a masked token, clears the entry, and invalidates cached repo access on disconnect", async () => {
    await act(async () => { renderer = TestRenderer.create(createElement(HuggingFaceIntegration)); });
    await act(async () => button("Connect").props.onClick());
    const input = renderer!.root.findByProps({ id: "hf-access-token" });
    expect(input.props.type).toBe("password");
    await act(async () => input.props.onChange({ currentTarget: { value: "hf_test_fixture" } }));
    await act(async () => renderer!.root.findByType("form").props.onSubmit({ preventDefault() {} }));
    expect(mocks.connect).toHaveBeenCalledWith("hf_test_fixture");
    expect(JSON.stringify(renderer!.toJSON())).not.toContain("hf_test_fixture");
    expect(JSON.stringify(renderer!.toJSON())).toContain("@fixture");
    await act(async () => button("Disconnect").props.onClick());
    expect(mocks.disconnect).toHaveBeenCalledOnce();
    expect(mocks.store.invalidateExplorerAccess).toHaveBeenCalledTimes(2);
  });

  it("keeps gated weights disabled until HF confirms access after the agreement", async () => {
    mocks.access.mockResolvedValueOnce("connect_required").mockResolvedValueOnce("approval_required").mockResolvedValueOnce("authorized");
    await act(async () => { renderer = TestRenderer.create(createElement(ExplorerSection)); });
    expect(renderer!.root.findByProps({ "data-hf-access": "connect_required" })).toBeDefined();
    expect(renderer!.root.findAllByProps({ "data-download-start": true })).toHaveLength(0);
    expect(mocks.store.loadGgufFiles).not.toHaveBeenCalled();
    await act(async () => button("Connect Hugging Face").props.onClick());
    expect(mocks.manage).toHaveBeenCalledOnce();
    await act(async () => button("Recheck access").props.onClick());
    expect(renderer!.root.findByProps({ "data-hf-access": "approval_required" })).toBeDefined();
    await act(async () => button("Review and agree").props.onClick());
    expect(mocks.open).toHaveBeenCalledWith("https://huggingface.co/example/model-GGUF");
    expect(mocks.store.loadGgufFiles).not.toHaveBeenCalled();
    await act(async () => button("Recheck access").props.onClick());
    expect(mocks.store.loadGgufFiles).toHaveBeenCalledWith("test", model.hfRepo);
    const download = renderer!.root.findAllByType("button").find(b => "data-download-start" in b.props);
    expect(download?.props.disabled).toBe(false);
    await act(async () => download!.props.onClick());
    expect(mocks.store.startDownloads).toHaveBeenCalledOnce();
  });

  it("permits anonymous public downloads", async () => {
    mocks.access.mockResolvedValue("public");
    await act(async () => { renderer = TestRenderer.create(createElement(ExplorerSection)); });
    expect(mocks.store.loadGgufFiles).toHaveBeenCalledWith("test", model.hfRepo);
    expect(renderer!.root.findAllByType("button").find(b => "data-download-start" in b.props)?.props.disabled).toBe(false);
    expect(mocks.connect).not.toHaveBeenCalled();
  });
});
