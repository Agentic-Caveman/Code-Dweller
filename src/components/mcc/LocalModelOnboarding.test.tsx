import TestRenderer, { act } from "react-test-renderer";
import { beforeEach, describe, expect, test, vi } from "vitest";
import { LocalModelOnboarding } from "./LocalModelOnboarding";

beforeEach(() => vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true));

describe("MCC local-model first-run flow", () => {
  test("offers real download, scan-folder, and runtime actions without a model count", async () => {
    const download = vi.fn();
    const folder = vi.fn();
    const runtime = vi.fn();
    let renderer!: TestRenderer.ReactTestRenderer;
    await act(async () => {
      renderer = TestRenderer.create(
        <LocalModelOnboarding onDownloadModel={download} onChooseFolder={folder} onInstallRuntime={runtime} onOpenStorage={vi.fn()} />,
      );
    });
    expect(renderer.root.findByProps({ "data-mcc-local-onboarding": true })).toBeDefined();
    expect(renderer.root.findAllByProps({ className: "mcc-onboarding-brand-layer mcc-onboarding-brand-layer-front" })).toHaveLength(1);
    expect(renderer.root.findAllByProps({ src: "/code-dweller-cave-icon.png" })).toHaveLength(3);
    expect(renderer.root.findAllByProps({ "data-model-library-count": true })).toHaveLength(0);
    await act(async () => renderer.root.findByProps({ "data-mcc-setup-download": true }).props.onClick());
    await act(async () => renderer.root.findByProps({ "data-mcc-setup-folder": true }).props.onClick());
    await act(async () => renderer.root.findByProps({ "data-mcc-setup-runtime": true }).props.onClick());
    expect(download).toHaveBeenCalledOnce();
    expect(folder).toHaveBeenCalledOnce();
    expect(runtime).toHaveBeenCalledOnce();
    await act(async () => renderer.unmount());
  });

  test("optional setup details provide a path to existing Model Storage", async () => {
    const storage = vi.fn();
    let renderer!: TestRenderer.ReactTestRenderer;
    await act(async () => {
      renderer = TestRenderer.create(<LocalModelOnboarding onDownloadModel={vi.fn()} onChooseFolder={vi.fn()} onInstallRuntime={vi.fn()} onOpenStorage={storage} importing error="Drive unavailable" />);
    });
    expect(renderer.root.findByProps({ "data-mcc-setup-folder": true }).props.disabled).toBe(true);
    expect(renderer.root.findAllByProps({ role: "alert" })).toHaveLength(1);
    await act(async () => renderer.root.findByProps({ "data-mcc-setup-more": true }).props.onClick());
    expect(renderer.root.findByProps({ "data-mcc-setup-more": true }).props["aria-expanded"]).toBe(true);
    const controls = renderer.root.findAllByType("button");
    const storageControl = controls.find((button) => button.props.onClick === storage);
    expect(storageControl).toBeDefined();
    await act(async () => storageControl!.props.onClick());
    expect(storage).toHaveBeenCalledOnce();
    await act(async () => renderer.unmount());
  });
});
