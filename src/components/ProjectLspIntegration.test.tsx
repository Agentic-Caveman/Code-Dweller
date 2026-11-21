import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import { act } from "react";
import { create, type ReactTestInstance, type ReactTestRenderer } from "react-test-renderer";

const { getLspGlobalSettings, setLspGlobalSettings, getComponentStatus, planComponentAction, applyComponentPlan, getLanguageSourceModes } = vi.hoisted(() => ({
  getLspGlobalSettings: vi.fn(), setLspGlobalSettings: vi.fn(),
  getComponentStatus: vi.fn(), planComponentAction: vi.fn(), applyComponentPlan: vi.fn(), getLanguageSourceModes: vi.fn(),
}));
vi.mock("../lib/projectLsp", async () => ({
  ...await vi.importActual<typeof import("../lib/projectLsp")>("../lib/projectLsp"),
  getLspGlobalSettings, setLspGlobalSettings, getComponentStatus,
  planComponentAction, applyComponentPlan, getLanguageSourceModes,
}));
import { ProjectLspIntegration } from "./ProjectLspIntegration";

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });
let view: ReactTestRenderer | undefined;
const emptyStatus = {
  stateRoot: "C:/flint", catalogSha256: "a".repeat(64), catalogSource: "embedded", target: "windows-x86_64",
  releaseOrigin: "https://example.test", detail: null,
  languages: ["rust", "python", "typescript", "go"].map((language) => ({
    language, components: [{
      componentId: ({ rust: "rust-analyzer", python: "pyright", typescript: "typescript-language-server", go: "gopls" } as Record<string, string>)[language],
      version: "1", installed: false, verified: false,
    }],
  })),
};
function withVerified(...languages: string[]) {
  return {
    ...emptyStatus,
    languages: emptyStatus.languages.map((row) =>
      languages.includes(row.language)
        ? { ...row, components: row.components.map((component) => ({ ...component, installed: true, verified: true })) }
        : row),
  };
}
function textOf(node: ReactTestInstance): string {
  return node.children.map((child) => typeof child === "string" ? child : textOf(child)).join("");
}
async function mount() { await act(async () => { view = create(<ProjectLspIntegration />); }); return view!; }
beforeEach(() => {
  getLspGlobalSettings.mockReset().mockResolvedValue({ installed: false, mode: null });
  setLspGlobalSettings.mockReset().mockImplementation(async (installed, mode) => ({ installed, mode }));
  let installed: string[] = [];
  getComponentStatus.mockReset().mockImplementation(async () => withVerified(...installed));
  planComponentAction.mockReset().mockImplementation(async (_action, { language }) => ({ token: `token-${language}` }));
  applyComponentPlan.mockReset().mockImplementation(async (token: string) => {
    installed = [...installed, token.replace("token-", "")];
    return { action: "install", status: withVerified(...installed) };
  });
  getLanguageSourceModes.mockReset().mockResolvedValue(["rust", "python", "typescript", "go"].map((language) => ({ language, mode: { mode: "auto" } })));
});
afterEach(async () => { if (view) await act(async () => view!.unmount()); view = undefined; });

describe("Flint LSP operator integration", () => {
  it("fresh install shows only an Install button and no project list or permission prompt", async () => {
    const renderer = await mount();
    expect(renderer.root.findByProps({ "data-lsp-install-integration": true })).toBeDefined();
    expect(renderer.root.findAllByProps({ "data-project-lsp-projects": true })).toHaveLength(0);
    expect(renderer.root.findAllByProps({ "data-lsp-language-row": "rust" })).toHaveLength(0);
    expect(renderer.root.findAllByProps({ role: "dialog" })).toHaveLength(0);
    expect(textOf(renderer.root)).not.toContain("permission");
    expect(getComponentStatus).not.toHaveBeenCalled();
  });

  it("Install enables the integration without a server download or agent approval", async () => {
    const renderer = await mount();
    await act(async () => renderer.root.findByProps({ "data-lsp-install-integration": true }).props.onClick());
    expect(setLspGlobalSettings).toHaveBeenCalledWith(true, null);
    expect(planComponentAction).not.toHaveBeenCalled();
    expect(renderer.root.findAllByProps({ "data-lsp-language-row": "rust" })).toHaveLength(1);
    expect(renderer.root.findByProps({ "data-lsp-activation-select": true }).props.value).toBe("");
  });

  it("single-language Install applies a reviewed catalog plan without an agent prompt", async () => {
    getLspGlobalSettings.mockResolvedValue({ installed: true, mode: null });
    const renderer = await mount();
    await act(async () => renderer.root.findByProps({ "data-lsp-action": "install-python" }).props.onClick());
    expect(planComponentAction).toHaveBeenCalledWith("install", { language: "python" });
    expect(applyComponentPlan).toHaveBeenCalledWith("token-python");
    expect(renderer.root.findAllByProps({ role: "dialog" })).toHaveLength(0);
  });

  it("a previous server version offers Upgrade through Flint's reviewed repair plan", async () => {
    getLspGlobalSettings.mockResolvedValue({ installed: true, mode: "perProject" });
    const outdated = {
      ...emptyStatus,
      languages: emptyStatus.languages.map((row) => row.language === "rust"
        ? { ...row, components: [{
          componentId: "rust-analyzer", version: "2", installed: true, verified: false,
          detail: "a previous catalog version is installed; upgrade available",
        }] }
        : row),
    };
    getComponentStatus.mockResolvedValue(outdated);
    const renderer = await mount();
    const rust = renderer.root.findByProps({ "data-lsp-language-row": "rust" });
    expect(textOf(rust)).toContain("Upgrade available");
    await act(async () => rust.findByProps({ "data-lsp-action": "install-rust" }).props.onClick());
    expect(planComponentAction).toHaveBeenCalledWith("repair", { language: "rust" });
    expect(applyComponentPlan).toHaveBeenCalledWith("token-rust");
  });

  it("verified servers offer a reviewed Reinstall, not a redundant Install", async () => {
    getLspGlobalSettings.mockResolvedValue({ installed: true, mode: "perProject" });
    getComponentStatus.mockResolvedValue(withVerified("rust"));
    const renderer = await mount();
    const rust = renderer.root.findByProps({ "data-lsp-language-row": "rust" });
    expect(rust.findAllByProps({ "data-lsp-action": "install-rust" })).toHaveLength(0);
    await act(async () => rust.findByProps({ "data-lsp-action": "reinstall-rust" }).props.onClick());
    expect(planComponentAction).toHaveBeenCalledWith("repair", { language: "rust" });
    expect(applyComponentPlan).toHaveBeenCalledWith("token-rust");
  });

  it("a shared dependency does not mislabel another language as needing repair", async () => {
    getLspGlobalSettings.mockResolvedValue({ installed: true, mode: "perProject" });
    getComponentStatus.mockResolvedValue({ ...emptyStatus, languages: emptyStatus.languages.map((row) =>
      row.language === "python" ? { ...row, components: [
        { componentId: "node-runtime", version: "1", installed: true, verified: true },
        { componentId: "pyright", version: "1", installed: false, verified: false },
      ] } : row) });
    const renderer = await mount();
    const python = renderer.root.findByProps({ "data-lsp-language-row": "python" });
    expect(textOf(python)).toContain("Not installed");
    expect(textOf(python)).toContain("Install");
    expect(textOf(python)).not.toContain("Repair");
  });

  it("Per Project persists immediately, while Always on first explains the four languages", async () => {
    getLspGlobalSettings.mockResolvedValue({ installed: true, mode: null });
    const renderer = await mount();
    await act(async () => renderer.root.findByProps({ "data-lsp-activation-select": true }).props.onChange({ target: { value: "alwaysOn" } }));
    expect(setLspGlobalSettings).not.toHaveBeenCalled();
    expect(textOf(renderer.root.findByProps({ role: "dialog" }))).toContain("Rust, Python, TypeScript/JavaScript, and Go");
    await act(async () => renderer.root.findByProps({ "data-lsp-mode-per-project": true }).props.onClick());
    expect(setLspGlobalSettings).toHaveBeenCalledWith(true, "perProject");
    expect(renderer.root.findAllByProps({ role: "dialog" })).toHaveLength(0);
  });

  it("turns activation Off without uninstalling Flint LSP", async () => {
    getLspGlobalSettings.mockResolvedValue({ installed: true, mode: "perProject" });
    const renderer = await mount();
    const select = renderer.root.findByProps({ "data-lsp-activation-select": true });
    expect(select.findAllByType("option").map((option) => option.children.join(""))).toEqual([
      "Off", "Always on", "Per Project",
    ]);

    await act(async () => select.props.onChange({ target: { value: "" } }));

    expect(setLspGlobalSettings).toHaveBeenCalledWith(true, null);
    expect(renderer.root.findByProps({ "data-lsp-activation-select": true }).props.value).toBe("");
    expect(renderer.root.findAllByProps({ role: "dialog" })).toHaveLength(0);
    expect(renderer.root.findAllByProps({ "data-lsp-language-row": "rust" })).toHaveLength(1);
  });

  it("Always on installs all four languages before saving the mode", async () => {
    getLspGlobalSettings.mockResolvedValue({ installed: true, mode: null });
    const renderer = await mount();
    await act(async () => renderer.root.findByProps({ "data-lsp-activation-select": true }).props.onChange({ target: { value: "alwaysOn" } }));
    await act(async () => renderer.root.findByProps({ "data-lsp-mode-install-all": true }).props.onClick());
    expect(planComponentAction.mock.calls.map(([, { language }]) => language)).toEqual(["rust", "python", "typescript", "go"]);
    expect(setLspGlobalSettings).toHaveBeenCalledWith(true, "alwaysOn");
  });

  it("closes the modal, preserves existing verified languages, and shows missing languages in progress", async () => {
    getLspGlobalSettings.mockResolvedValue({ installed: true, mode: null });
    getComponentStatus.mockResolvedValue(withVerified("rust", "typescript"));
    let completePython!: (value: unknown) => void;
    let completeGo!: (value: unknown) => void;
    applyComponentPlan.mockImplementation((token: string) =>
      new Promise((resolve) => {
        if (token === "token-python") completePython = resolve;
        else if (token === "token-go") completeGo = resolve;
        else throw new Error(`Unexpected existing language install: ${token}`);
      }));
    const renderer = await mount();
    await act(async () => renderer.root.findByProps({ "data-lsp-activation-select": true })
      .props.onChange({ target: { value: "alwaysOn" } }));
    await act(async () => {
      renderer.root.findByProps({ "data-lsp-mode-install-all": true }).props.onClick();
      await Promise.resolve();
    });
    expect(renderer.root.findAllByProps({ "data-lsp-mode-modal": true })).toHaveLength(0);
    expect(renderer.root.findByProps({ "data-lsp-activation-select": true }).props.value).toBe("alwaysOn");
    expect(textOf(renderer.root.findByProps({ "data-lsp-language-row": "rust" }))).toContain("Installed and verified");
    expect(textOf(renderer.root.findByProps({ "data-lsp-language-row": "typescript" }))).toContain("Installed and verified");
    expect(renderer.root.findByProps({ "data-lsp-install-progress": "python" })).toBeDefined();
    expect(textOf(renderer.root.findByProps({ "data-lsp-language-row": "python" }))).toContain("2 of 4 languages verified");
    expect(textOf(renderer.root.findByProps({ "data-lsp-language-row": "go" }))).toContain("Queued");
    expect(setLspGlobalSettings).not.toHaveBeenCalled();
    expect(planComponentAction.mock.calls.map(([, { language }]) => language)).toEqual(["python"]);

    await act(async () => {
      completePython({ action: "install", status: withVerified("rust", "typescript", "python") });
      await Promise.resolve();
    });
    expect(renderer.root.findByProps({ "data-lsp-install-progress": "go" })).toBeDefined();
    expect(textOf(renderer.root.findByProps({ "data-lsp-language-row": "python" }))).toContain("Installed and verified");
    expect(planComponentAction.mock.calls.map(([, { language }]) => language)).toEqual(["python", "go"]);
    await act(async () => {
      completeGo({ action: "install", status: withVerified("rust", "typescript", "python", "go") });
      await Promise.resolve();
    });
    expect(setLspGlobalSettings).toHaveBeenCalledWith(true, "alwaysOn");
    expect(renderer.root.findAllByProps({ "data-lsp-install-progress": "go" })).toHaveLength(0);
    expect(textOf(renderer.root.findByProps({ "data-lsp-language-row": "go" }))).toContain("Installed and verified");
  });

  it("does not plan or download anything when all four languages are already verified", async () => {
    getLspGlobalSettings.mockResolvedValue({ installed: true, mode: null });
    getComponentStatus.mockResolvedValue(withVerified("rust", "python", "typescript", "go"));
    const renderer = await mount();
    await act(async () => renderer.root.findByProps({ "data-lsp-activation-select": true })
      .props.onChange({ target: { value: "alwaysOn" } }));
    await act(async () => renderer.root.findByProps({ "data-lsp-mode-install-all": true }).props.onClick());
    expect(planComponentAction).not.toHaveBeenCalled();
    expect(applyComponentPlan).not.toHaveBeenCalled();
    expect(setLspGlobalSettings).toHaveBeenCalledWith(true, "alwaysOn");
    expect(renderer.root.findAllByProps({ role: "dialog" })).toHaveLength(0);
  });

  it("leaves activation unchanged and shows the failed language when an install fails", async () => {
    getLspGlobalSettings.mockResolvedValue({ installed: true, mode: null });
    getComponentStatus.mockResolvedValue(withVerified("rust", "typescript"));
    applyComponentPlan.mockRejectedValue(new Error("Verified download failed"));
    const renderer = await mount();
    await act(async () => renderer.root.findByProps({ "data-lsp-activation-select": true })
      .props.onChange({ target: { value: "alwaysOn" } }));
    await act(async () => renderer.root.findByProps({ "data-lsp-mode-install-all": true }).props.onClick());
    expect(renderer.root.findAllByProps({ role: "dialog" })).toHaveLength(0);
    expect(setLspGlobalSettings).not.toHaveBeenCalledWith(true, "alwaysOn");
    expect(renderer.root.findByProps({ "data-lsp-activation-select": true }).props.value).toBe("");
    expect(textOf(renderer.root.findByProps({ "data-lsp-language-row": "python" }))).toContain("Installation failed");
    expect(textOf(renderer.root.findByProps({ "data-lsp-language-row": "rust" }))).toContain("Installed and verified");
    expect(textOf(renderer.root.findByProps({ role: "alert" }))).toContain("Verified download failed");
  });
});
