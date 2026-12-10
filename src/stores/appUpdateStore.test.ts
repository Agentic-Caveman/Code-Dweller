import { beforeEach, describe, expect, it, vi } from "vitest";

const mocks = vi.hoisted(() => ({
  check: vi.fn(),
  getVersion: vi.fn(async () => "0.1.0"),
  relaunch: vi.fn(async () => undefined),
  invoke: vi.fn(),
}));

vi.mock("@tauri-apps/api/core", () => ({ isTauri: () => true, invoke: mocks.invoke }));
vi.mock("@tauri-apps/api/app", () => ({ getVersion: mocks.getVersion }));
vi.mock("@tauri-apps/plugin-updater", () => ({ check: mocks.check }));
vi.mock("@tauri-apps/plugin-process", () => ({ relaunch: mocks.relaunch }));

import { useAppUpdateStore } from "./appUpdateStore";

beforeEach(() => {
  mocks.check.mockReset();
  mocks.getVersion.mockReset().mockResolvedValue("0.1.0");
  mocks.relaunch.mockClear();
  mocks.invoke.mockReset().mockResolvedValue("packaged");
  useAppUpdateStore.setState({
    phase: "idle", updateMode: null, currentVersion: null, availableVersion: null,
    notes: null, error: null, downloaded: 0, total: null, dismissedVersion: null,
    lastCheckAt: null,
  });
  vi.stubGlobal("navigator", { userAgent: "Windows" });
});

describe("app update lifecycle", () => {
  it("announces a newer release for source builds without retaining or installing its artifact", async () => {
    mocks.invoke.mockResolvedValue("source");
    const update = { version: "0.2.0", body: "Fixes", close: vi.fn(), downloadAndInstall: vi.fn() };
    mocks.check.mockResolvedValueOnce(update).mockRejectedValueOnce(new Error("offline"));
    await useAppUpdateStore.getState().checkForUpdates(true);
    expect(useAppUpdateStore.getState()).toMatchObject({ updateMode: "source", phase: "available", availableVersion: "0.2.0" });
    expect(update.close).toHaveBeenCalledOnce();
    await useAppUpdateStore.getState().installUpdate();
    expect(update.downloadAndInstall).not.toHaveBeenCalled();
    expect(mocks.relaunch).not.toHaveBeenCalled();
    await useAppUpdateStore.getState().checkForUpdates(true);
    expect(useAppUpdateStore.getState()).toMatchObject({ phase: "available", availableVersion: "0.2.0" });
  });

  it.each(["0.2.0", "0.3.0"])("clears a source notice when the rebuilt version %s is current or ahead", async (version) => {
    mocks.invoke.mockResolvedValue("source");
    const update = { version: "0.2.0", close: vi.fn(), downloadAndInstall: vi.fn() };
    mocks.check.mockResolvedValueOnce(update).mockResolvedValueOnce(null);
    await useAppUpdateStore.getState().checkForUpdates();
    expect(useAppUpdateStore.getState().phase).toBe("available");
    mocks.getVersion.mockResolvedValue(version);
    await useAppUpdateStore.getState().checkForUpdates();
    expect(useAppUpdateStore.getState()).toMatchObject({ currentVersion: version, phase: "current", availableVersion: null });
    expect(update.downloadAndInstall).not.toHaveBeenCalled();
  });

  it("fails closed if the native update mode cannot be determined", async () => {
    mocks.invoke.mockResolvedValue("unknown");
    await useAppUpdateStore.getState().checkForUpdates();
    expect(useAppUpdateStore.getState().phase).toBe("error");
    expect(mocks.check).not.toHaveBeenCalled();
    await useAppUpdateStore.getState().installUpdate();
    expect(mocks.relaunch).not.toHaveBeenCalled();
  });

  it("allows repeated silent checks after a previous successful check", async () => {
    mocks.check.mockResolvedValue(null);
    await useAppUpdateStore.getState().checkForUpdates(true);
    const firstCheckAt = useAppUpdateStore.getState().lastCheckAt;
    expect(firstCheckAt).toBeTypeOf("number");
    expect(useAppUpdateStore.getState().phase).toBe("current");
    await useAppUpdateStore.getState().checkForUpdates(true);
    expect(mocks.check).toHaveBeenCalledTimes(2);
    expect(useAppUpdateStore.getState().phase).toBe("current");
  });

  it("preserves an available update if a later silent refresh fails", async () => {
    const available = { version: "0.2.0", body: "Fixes", close: vi.fn(), downloadAndInstall: vi.fn() };
    mocks.check.mockResolvedValueOnce(available).mockRejectedValueOnce(new Error("offline"));
    await useAppUpdateStore.getState().checkForUpdates(true);
    await useAppUpdateStore.getState().checkForUpdates(true);
    expect(mocks.check).toHaveBeenCalledTimes(2);
    expect(useAppUpdateStore.getState().availableVersion).toBe("0.2.0");
    expect(useAppUpdateStore.getState().phase).toBe("available");
    expect(available.close).not.toHaveBeenCalled();
  });

  it("does not close the signed update handle when refresh returns the same handle", async () => {
    const downloadAndInstall = vi.fn();
    const update = { version: "0.2.0", body: "Fixes", close: vi.fn(), downloadAndInstall };
    mocks.check.mockResolvedValue(update);
    await useAppUpdateStore.getState().checkForUpdates(true);
    await useAppUpdateStore.getState().checkForUpdates(true);
    expect(update.close).not.toHaveBeenCalled();
    await useAppUpdateStore.getState().installUpdate();
    expect(downloadAndInstall).toHaveBeenCalledOnce();
  });

  it("does not falsely report current after a failed periodic refresh", async () => {
    mocks.check.mockResolvedValueOnce(null).mockRejectedValueOnce(new Error("offline"));
    await useAppUpdateStore.getState().checkForUpdates(true);
    expect(useAppUpdateStore.getState().phase).toBe("current");
    await useAppUpdateStore.getState().checkForUpdates(true);
    expect(useAppUpdateStore.getState().phase).toBe("idle");
    expect(useAppUpdateStore.getState().error).toBeNull();
  });

  it("checks without installing or restarting until a user explicitly chooses to install", async () => {
    const downloadAndInstall = vi.fn(async (cb: (event: unknown) => void) => {
      cb({ event: "Started", data: { contentLength: 100 } });
      cb({ event: "Progress", data: { chunkLength: 60 } });
      cb({ event: "Finished" });
    });
    mocks.check.mockResolvedValue({ version: "0.2.0", body: "Fixes", close: vi.fn(), downloadAndInstall });
    await useAppUpdateStore.getState().checkForUpdates(true);
    expect(useAppUpdateStore.getState().phase).toBe("available");
    expect(useAppUpdateStore.getState().availableVersion).toBe("0.2.0");
    expect(downloadAndInstall).not.toHaveBeenCalled();
    await useAppUpdateStore.getState().installUpdate();
    expect(downloadAndInstall).toHaveBeenCalledOnce();
    expect(useAppUpdateStore.getState().downloaded).toBe(60);
    expect(useAppUpdateStore.getState().phase).toBe("installing");
    expect(mocks.relaunch).not.toHaveBeenCalled();
  });

  it("does not show startup network failures but shows manual check failures", async () => {
    mocks.check.mockRejectedValue(new Error("offline"));
    await useAppUpdateStore.getState().checkForUpdates(true);
    expect(useAppUpdateStore.getState().phase).toBe("idle");
    await useAppUpdateStore.getState().checkForUpdates();
    expect(useAppUpdateStore.getState().phase).toBe("error");
    expect(useAppUpdateStore.getState().error).toContain("offline");
  });

  it("supports no-update responses without performing installation", async () => {
    mocks.check.mockResolvedValue(null);
    await useAppUpdateStore.getState().checkForUpdates();
    expect(useAppUpdateStore.getState().phase).toBe("current");
    expect(useAppUpdateStore.getState().currentVersion).toBe("0.1.0");
  });
});
