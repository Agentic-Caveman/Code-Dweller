import { afterEach, beforeEach, expect, test, vi } from "vitest";
import TestRenderer, { act } from "react-test-renderer";
import { useDependencyInstall } from "./useDependencyInstall";
import type { DependencyUpdate, DepInstallProgress } from "../ipc/deps";

const mocks = vi.hoisted(() => ({
  state: vi.fn(),
  check: vi.fn(),
  install: vi.fn(),
  uninstall: vi.fn(),
  listen: vi.fn(),
}));

vi.mock("../ipc/deps", () => ({
  dependencyState: mocks.state,
  checkDependencyUpdate: mocks.check,
  installDependency: mocks.install,
  uninstallDependency: mocks.uninstall,
  DEPS_INSTALL_PROGRESS_EVENT: "deps-install:progress",
}));
vi.mock("@tauri-apps/api/event", () => ({ listen: mocks.listen }));

const id = "messaging-bridge";
let current: ReturnType<typeof useDependencyInstall>;
let renderer: TestRenderer.ReactTestRenderer | null = null;
let progressHandler: ((event: { payload: DepInstallProgress }) => void) | null = null;

function Harness({ componentId = id }: { componentId?: string }) {
  current = useDependencyInstall(componentId);
  return <div />;
}

function result(status: DependencyUpdate["status"]): DependencyUpdate {
  return {
    id,
    status,
    installedVersion: "0.2.0",
    availableVersion: "bundle-1.46.0",
    installedLane: null,
    resolvedLane: null,
    detail: null,
  };
}

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  mocks.state.mockReset().mockResolvedValue({ id, installed: true, version: "0.2.0", path: "E:/deps/messaging-bridge" });
  mocks.check.mockReset().mockResolvedValue(result("update-available"));
  mocks.install.mockReset().mockResolvedValue(undefined);
  mocks.uninstall.mockReset().mockResolvedValue(undefined);
  progressHandler = null;
  mocks.listen.mockReset().mockImplementation(async (_event: string, handler: typeof progressHandler) => {
    progressHandler = handler;
    return () => { progressHandler = null; };
  });
});

afterEach(async () => {
  await act(async () => { renderer?.unmount(); });
  renderer = null;
  vi.unstubAllGlobals();
});

async function mount(componentId = id) {
  await act(async () => { renderer = TestRenderer.create(<Harness componentId={componentId} />); });
}

test("every managed dependency uses the shared installer and update checker", async () => {
  await mount();
  expect(mocks.check).not.toHaveBeenCalled();
  await act(async () => { await current.checkUpdate(); });
  expect(current.updateAvailable).toBe(true);
  await act(async () => { await current.install(); });
  expect(mocks.install).toHaveBeenCalledOnce();
  expect(mocks.install).toHaveBeenCalledWith(id);
  expect(current.installing).toBe(true);
  await act(async () => {
    progressHandler?.({ payload: {
      component: id, phase: "ready", downloadedBytes: 0, totalBytes: null, file: null, message: "Installed",
    } });
  });
  expect(current.installing).toBe(false);
  expect(mocks.state).toHaveBeenCalledTimes(2);
  expect(mocks.check).toHaveBeenCalledTimes(2);
});

test("rejected installs stop the spinner and surface the error", async () => {
  await mount();
  mocks.install.mockRejectedValueOnce(new Error("installer unavailable"));
  await act(async () => { await expect(current.install()).rejects.toThrow("installer unavailable"); });
  expect(current.installing).toBe(false);
  expect(current.progress?.phase).toBe("failed");
  expect(current.progress?.message).toContain("installer unavailable");
});

test("failed update checks are unknown, never silently current", async () => {
  await mount();
  mocks.check.mockRejectedValueOnce(new Error("offline"));
  await act(async () => { await current.checkUpdate(); });
  expect(current.update?.status).toBe("unknown");
  expect(current.update?.detail).toContain("offline");
  expect(current.updateAvailable).toBe(false);
});

test("uninstall calls the shared backend and refreshes state", async () => {
  await mount();
  await act(async () => { await current.checkUpdate(); });
  mocks.state.mockResolvedValueOnce({ id, installed: false, version: null, path: "E:/deps/messaging-bridge" });
  await act(async () => { await current.uninstall(); });
  expect(mocks.uninstall).toHaveBeenCalledWith(id);
  expect(current.installed).toBe(false);
  expect(current.update).toBeNull();
});


test("runtime license agreement is explicitly conveyed to the native installer", async () => {
  await mount("llama-runtime");
  await act(async () => { await current.install("a".repeat(64)); });
  expect(mocks.install).toHaveBeenCalledExactlyOnceWith("llama-runtime", "a".repeat(64));
});
