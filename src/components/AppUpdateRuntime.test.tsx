import { StrictMode } from "react";
import TestRenderer, { act } from "react-test-renderer";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => ({
  check: vi.fn(),
  getVersion: vi.fn(async () => "0.1.0"),
  relaunch: vi.fn(async () => undefined),
  invoke: vi.fn(),
  checkRuntime: vi.fn(),
  openRuntime: vi.fn(),
}));
vi.mock("../ipc/deps", () => ({ checkDependencyUpdate: mocks.checkRuntime }));
vi.mock("@tauri-apps/api/core", () => ({ isTauri: () => true, invoke: mocks.invoke }));
vi.mock("@tauri-apps/api/app", () => ({ getVersion: mocks.getVersion }));
vi.mock("@tauri-apps/plugin-updater", () => ({ check: mocks.check }));
vi.mock("@tauri-apps/plugin-process", () => ({ relaunch: mocks.relaunch }));

import { AppUpdateRuntime, AppUpdateSettingsCard, APP_UPDATE_CHECK_INTERVAL_MS } from "./AppUpdateRuntime";
import { useAppUpdateStore } from "../stores/appUpdateStore";

let renderer: TestRenderer.ReactTestRenderer | undefined;
let fakeWindow: EventTarget;
let fakeDocument: EventTarget & { hidden: boolean };
const START = Date.parse("2026-11-20T14:00:00Z");

beforeEach(() => {
  vi.useFakeTimers({ toFake: ["Date", "setInterval", "clearInterval"] });
  vi.setSystemTime(START);
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  fakeWindow = Object.assign(new EventTarget(), {
    setInterval: (...args: Parameters<typeof setInterval>) => setInterval(...args),
    clearInterval: (id: number) => clearInterval(id),
  });
  fakeDocument = Object.assign(new EventTarget(), { hidden: false });
  vi.stubGlobal("window", fakeWindow);
  vi.stubGlobal("document", fakeDocument);
  vi.stubGlobal("navigator", { userAgent: "Windows" });
  mocks.check.mockReset().mockResolvedValue(null);
  mocks.checkRuntime.mockReset().mockResolvedValue({ status: "not-installed" });
  mocks.openRuntime.mockClear();
  mocks.getVersion.mockReset().mockResolvedValue("0.1.0");
  mocks.invoke.mockReset().mockResolvedValue("packaged");
  useAppUpdateStore.setState({
    phase: "idle", updateMode: null, currentVersion: null, availableVersion: null,
    notes: null, error: null, downloaded: 0, total: null,
    dismissedVersion: null, lastCheckAt: null,
  });
});

afterEach(async () => {
  if (renderer) {
    await act(async () => renderer?.unmount());
    renderer = undefined;
  }
  vi.clearAllTimers();
  vi.useRealTimers();
  vi.unstubAllGlobals();
});

async function mount(includeSettings = false) {
  await act(async () => {
    renderer = TestRenderer.create(<StrictMode><AppUpdateRuntime onOpenRuntime={mocks.openRuntime} />{includeSettings && <AppUpdateSettingsCard />}</StrictMode>);
  });
}

async function wake(event: "focus" | "visibilitychange") {
  await act(async () => {
    (event === "focus" ? fakeWindow : fakeDocument).dispatchEvent(new Event(event));
  });
}

describe("automatic app update checks", () => {
  it("shows manual source release notices in both surfaces and still checks the separate runtime", async () => {
    mocks.invoke.mockResolvedValue("source");
    const update = { version: "0.2.0", body: "Fixes", close: vi.fn(), downloadAndInstall: vi.fn() };
    mocks.check.mockResolvedValue(update);
    mocks.checkRuntime.mockResolvedValue({ status: "update-available", installedVersion: "old", availableVersion: "new", resolvedLane: "cuda" });
    await mount(true);
    expect(renderer?.root.findAllByProps({ "data-app-update-manual": true })).toHaveLength(1);
    expect(renderer?.root.findAllByProps({ "data-app-update-settings-manual": true })).toHaveLength(1);
    expect(renderer?.root.findAllByProps({ "data-app-update-install": true })).toHaveLength(0);
    expect(renderer?.root.findAllByProps({ "data-app-update-settings-install": true })).toHaveLength(0);
    expect(mocks.checkRuntime).toHaveBeenCalledWith("llama-runtime");
    expect(renderer?.root.findAllByProps({ "data-runtime-update-recommendation": true })).toHaveLength(1);
    mocks.getVersion.mockResolvedValue("0.2.0");
    mocks.check.mockResolvedValue(null);
    await act(async () => { await useAppUpdateStore.getState().checkForUpdates(); });
    expect(renderer?.root.findAllByProps({ "data-app-update-notice": true })).toHaveLength(0);
    expect(renderer?.root.findAllByProps({ "data-app-update-settings-manual": true })).toHaveLength(0);
    expect(update.downloadAndInstall).not.toHaveBeenCalled();
  });

  it("retries an offline startup check when the interval expires without spamming retries", async () => {
    mocks.check.mockRejectedValueOnce(new Error("offline")).mockResolvedValue(null);
    await mount();
    expect(mocks.check).toHaveBeenCalledTimes(1);
    expect(useAppUpdateStore.getState().phase).toBe("idle");
    await wake("focus");
    await wake("focus");
    expect(mocks.check).toHaveBeenCalledTimes(1);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(APP_UPDATE_CHECK_INTERVAL_MS);
    });
    expect(mocks.check).toHaveBeenCalledTimes(2);
    expect(useAppUpdateStore.getState().phase).toBe("current");
  });

  it("checks at startup and every two hours, not on every minute tick", async () => {
    await mount();
    expect(mocks.check).toHaveBeenCalledTimes(1);
    expect(useAppUpdateStore.getState().lastCheckAt).toBe(START);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(APP_UPDATE_CHECK_INTERVAL_MS - 60_000);
    });
    expect(mocks.check).toHaveBeenCalledTimes(1);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(60_000);
    });
    expect(mocks.check).toHaveBeenCalledTimes(2);
    await act(async () => {
      await vi.advanceTimersByTimeAsync(60_000);
    });
    expect(mocks.check).toHaveBeenCalledTimes(2);
  });

  it("catches up immediately after a long sleep on focus or becoming visible", async () => {
    await mount();
    vi.setSystemTime(START + APP_UPDATE_CHECK_INTERVAL_MS + 5_000);
    await wake("focus");
    expect(mocks.check).toHaveBeenCalledTimes(2);
    await wake("focus");
    expect(mocks.check).toHaveBeenCalledTimes(2);

    fakeDocument.hidden = true;
    vi.setSystemTime(START + APP_UPDATE_CHECK_INTERVAL_MS * 2 + 10_000);
    await wake("visibilitychange");
    expect(mocks.check).toHaveBeenCalledTimes(2);
    fakeDocument.hidden = false;
    await wake("visibilitychange");
    expect(mocks.check).toHaveBeenCalledTimes(3);
  });

  it("counts a manual check toward the two-hour interval", async () => {
    await mount();
    vi.setSystemTime(START + 60 * 60_000);
    await act(async () => {
      await useAppUpdateStore.getState().checkForUpdates();
    });
    expect(mocks.check).toHaveBeenCalledTimes(2);
    vi.setSystemTime(START + APP_UPDATE_CHECK_INTERVAL_MS);
    await wake("focus");
    expect(mocks.check).toHaveBeenCalledTimes(2);
    vi.setSystemTime(START + APP_UPDATE_CHECK_INTERVAL_MS + 60 * 60_000);
    await wake("focus");
    expect(mocks.check).toHaveBeenCalledTimes(3);
  });

  it("keeps installation opt-in even after repeated scheduled checks", async () => {
    const install = vi.fn();
    mocks.check.mockResolvedValue({
      version: "0.2.0", body: "Fixes", close: vi.fn(), downloadAndInstall: install,
    });
    await mount();
    expect(useAppUpdateStore.getState().phase).toBe("available");
    await act(async () => {
      await vi.advanceTimersByTimeAsync(APP_UPDATE_CHECK_INTERVAL_MS);
    });
    expect(mocks.check).toHaveBeenCalledTimes(2);
    expect(install).not.toHaveBeenCalled();
    expect(useAppUpdateStore.getState().phase).toBe("available");
  });

  it("recommends a separate runtime update on startup only when applicable", async () => {
    mocks.checkRuntime.mockResolvedValue({ status: "update-available", installedVersion: "old", availableVersion: "new", resolvedLane: "cuda" });
    await mount();
    expect(mocks.checkRuntime).toHaveBeenCalledWith("llama-runtime");
    expect(renderer?.root.findAllByProps({ "data-runtime-update-recommendation": true })).toHaveLength(1);
    await act(async () => renderer?.root.findByProps({ "data-runtime-update-open": true }).props.onClick());
    expect(mocks.openRuntime).toHaveBeenCalledTimes(1);
    expect(renderer?.root.findAllByProps({ "data-runtime-update-recommendation": true })).toHaveLength(0);
    mocks.checkRuntime.mockResolvedValue({ status: "current" });
    await act(async () => { await vi.advanceTimersByTimeAsync(APP_UPDATE_CHECK_INTERVAL_MS); });
    expect(renderer?.root.findAllByProps({ "data-runtime-update-recommendation": true })).toHaveLength(0);
  });

  it("removes the timer and wake listeners when the runtime unmounts", async () => {
    await mount();
    expect(vi.getTimerCount()).toBe(1);
    await act(async () => renderer?.unmount());
    renderer = undefined;
    expect(vi.getTimerCount()).toBe(0);
    vi.setSystemTime(START + APP_UPDATE_CHECK_INTERVAL_MS + 60_000);
    await wake("focus");
    await wake("visibilitychange");
    expect(mocks.check).toHaveBeenCalledTimes(1);
  });
});
