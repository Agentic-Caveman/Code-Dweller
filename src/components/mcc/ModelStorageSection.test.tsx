import TestRenderer, { act } from "react-test-renderer";
import type { ReactNode } from "react";
import { beforeEach, describe, expect, test, vi } from "vitest";
import { invoke } from "../../diagnostics/transitionInstrumentation";
import {
  getModelStorageState, setModelDownloadDirectory, addModelDirectory, removeModelDirectory,
  type ModelStorageState,
} from "../../ipc/modelControl";
import { ModelStorageDialog, ModelStorageLauncher, ModelStorageSection } from "./ModelStorageSection";

vi.mock("../ui/ForegroundDialog", () => ({
  ForegroundDialog: ({ children, ariaLabel }: { children: ReactNode; ariaLabel: string }) => (
    <div role="dialog" aria-label={ariaLabel}>{children}</div>
  ),
}));

vi.mock("../../diagnostics/transitionInstrumentation", () => ({ invoke: vi.fn() }));
vi.mock("../../ipc/modelControl", () => ({
  getModelStorageState: vi.fn(),
  setModelDownloadDirectory: vi.fn(),
  addModelDirectory: vi.fn(),
  removeModelDirectory: vi.fn(),
}));

const getStorage = vi.mocked(getModelStorageState);
const setDownload = vi.mocked(setModelDownloadDirectory);
const addFolder = vi.mocked(addModelDirectory);
const unlinkFolder = vi.mocked(removeModelDirectory);
const pick = vi.mocked(invoke);

const initial: ModelStorageState = {
  downloadLocation: "C:\\Users\\User\\.codedweller\\models",
  defaultDownloadLocation: "C:\\Users\\User\\.codedweller\\models",
  usingDefaultDownloadLocation: true,
  additionalModelDirectories: [],
};

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  getStorage.mockReset().mockResolvedValue(initial);
  setDownload.mockReset();
  addFolder.mockReset();
  unlinkFolder.mockReset();
  pick.mockReset();
});

describe("Model Storage in MCC", () => {
  test("the Local Models header entry point is a cog, not a model-count badge", async () => {
    const onClick = vi.fn();
    let renderer!: TestRenderer.ReactTestRenderer;
    await act(async () => {
      renderer = TestRenderer.create(<ModelStorageLauncher onClick={onClick} />);
    });
    const trigger = renderer.root.findByProps({ "data-model-storage-open": true });
    expect(trigger.props["aria-label"]).toBe("Model storage settings");
    expect(renderer.root.findAllByProps({ "data-model-library-count": true })).toHaveLength(0);
    await act(async () => trigger.props.onClick());
    expect(onClick).toHaveBeenCalledOnce();
    await act(async () => renderer.unmount());
  });

  test("shows separate download and scan-only settings without requiring a model", async () => {
    let renderer!: TestRenderer.ReactTestRenderer;
    await act(async () => { renderer = TestRenderer.create(<ModelStorageSection onLibraryChanged={vi.fn()} />); });
    expect(renderer.root.findAllByProps({ "data-model-download-location": true })).toHaveLength(1);
    expect(renderer.root.findAllByProps({ "data-model-additional-directories": true })).toHaveLength(1);
    expect(renderer.root.findAllByProps({ "data-model-storage-add-directory": true })).toHaveLength(1);
    expect(renderer.root.findAllByProps({ "data-model-storage-reset-download": true })).toHaveLength(0);
    await act(async () => renderer.unmount());
  });

  test("choosing a download folder changes only the download destination", async () => {
    const next: ModelStorageState = { ...initial, usingDefaultDownloadLocation: false, downloadLocation: "D:\\AI\\Models" };
    pick.mockResolvedValue("D:\\AI\\Models");
    setDownload.mockResolvedValue(next);
    const refresh = vi.fn().mockResolvedValue(undefined);
    let renderer!: TestRenderer.ReactTestRenderer;
    await act(async () => { renderer = TestRenderer.create(<ModelStorageSection onLibraryChanged={refresh} />); });
    await act(async () => { renderer.root.findByProps({ "data-model-storage-choose-download": true }).props.onClick(); });
    expect(setDownload).toHaveBeenCalledWith("D:\\AI\\Models");
    expect(addFolder).not.toHaveBeenCalled();
    expect(refresh).toHaveBeenCalledOnce();
    expect(renderer.root.findAllByProps({ "data-model-storage-reset-download": true })).toHaveLength(1);
    await act(async () => renderer.unmount());
  });

  test("linking and unlinking existing folders never invokes the download-location command", async () => {
    const linked: ModelStorageState = { ...initial, additionalModelDirectories: [{ id: "read-only-1", path: "E:\\GGUF" }] };
    pick.mockResolvedValue("E:\\GGUF");
    addFolder.mockResolvedValue(linked);
    unlinkFolder.mockResolvedValue(initial);
    const refresh = vi.fn().mockResolvedValue(undefined);
    let renderer!: TestRenderer.ReactTestRenderer;
    await act(async () => { renderer = TestRenderer.create(<ModelStorageSection onLibraryChanged={refresh} />); });
    await act(async () => renderer.root.findByProps({ "data-model-storage-add-directory": true }).props.onClick());
    expect(addFolder).toHaveBeenCalledWith("E:\\GGUF");
    expect(renderer.root.findAllByProps({ "data-model-storage-directory": "read-only-1" })).toHaveLength(1);
    await act(async () => renderer.root.findByProps({ "data-model-storage-remove-directory": "read-only-1" }).props.onClick());
    expect(unlinkFolder).toHaveBeenCalledWith("read-only-1");
    expect(setDownload).not.toHaveBeenCalled();
    expect(refresh).toHaveBeenCalledTimes(2);
    await act(async () => renderer.unmount());
  });

  test("opens the storage options in one modal with a working close action", async () => {
    const onClose = vi.fn();
    let renderer!: TestRenderer.ReactTestRenderer;
    await act(async () => {
      renderer = TestRenderer.create(
        <ModelStorageDialog onClose={onClose} onLibraryChanged={vi.fn()} />,
      );
    });
    expect(renderer.root.findAllByProps({ role: "dialog", "aria-label": "Model Storage" })).toHaveLength(1);
    expect(renderer.root.findAllByProps({ "data-model-storage-dialog": true })).toHaveLength(1);
    expect(renderer.root.findAllByProps({ "data-model-download-location": true })).toHaveLength(1);
    expect(renderer.root.findAllByProps({ "data-model-additional-directories": true })).toHaveLength(1);
    expect(renderer.root.findAllByProps({ "aria-expanded": true })).toHaveLength(0);
    await act(async () => renderer.root.findByProps({ "data-model-storage-close": true }).props.onClick());
    expect(onClose).toHaveBeenCalledOnce();
    await act(async () => renderer.unmount());
  });
});
