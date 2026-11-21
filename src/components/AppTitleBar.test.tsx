import TestRenderer, { act } from "react-test-renderer";
import { readFileSync } from "node:fs";
import { beforeEach, afterEach, describe, expect, test, vi } from "vitest";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { AppTitleBar } from "./AppTitleBar";

vi.mock("@tauri-apps/api/window", () => ({ getCurrentWindow: vi.fn() }));

const current = {
  isMaximized: vi.fn().mockResolvedValue(true),
  onResized: vi.fn().mockResolvedValue(() => undefined),
  startDragging: vi.fn().mockResolvedValue(undefined),
  toggleMaximize: vi.fn().mockResolvedValue(undefined),
  minimize: vi.fn().mockResolvedValue(undefined),
  close: vi.fn().mockResolvedValue(undefined),
};

beforeEach(() => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  vi.stubGlobal("__TAURI_INTERNALS__", {});
  vi.mocked(getCurrentWindow).mockReturnValue(current as unknown as ReturnType<typeof getCurrentWindow>);
  for (const method of Object.values(current)) method.mockClear();
  current.isMaximized.mockResolvedValue(true);
});

afterEach(() => vi.unstubAllGlobals());

describe("custom main title bar", () => {
  test("Tauri removes only the main native title bar and permits its custom controls", () => {
    const config = JSON.parse(readFileSync(new URL("../../src-tauri/tauri.conf.json", import.meta.url), "utf8"));
    const main = config.app.windows.find((entry: { label: string }) => entry.label === "main");
    expect(main.decorations).toBe(false);
    // Local debug config is intentionally ignored by Git; it can replace the
    // entire windows[] array. Rust startup must enforce this after merging.
    const startup = readFileSync(new URL("../../src-tauri/src/lib.rs", import.meta.url), "utf8");
    expect(startup).toContain("window.set_decorations(false)");
    const capability = JSON.parse(readFileSync(new URL("../../src-tauri/capabilities/default.json", import.meta.url), "utf8"));
    for (const permission of [
      "core:window:allow-close",
      "core:window:allow-minimize",
      "core:window:allow-toggle-maximize",
      "core:window:allow-is-maximized",
      "core:window:allow-start-dragging",
    ]) {
      expect(capability.permissions).toContain(permission);
    }
  });

  test("uses real branded icon and wordmark with a clipped decorative footer", async () => {
    let renderer!: TestRenderer.ReactTestRenderer;
    await act(async () => { renderer = TestRenderer.create(<AppTitleBar />); });
    expect(renderer.root.findByProps({ "data-app-titlebar": true })).toBeDefined();
    expect(renderer.root.findByProps({ src: "/code-dweller-cave-icon.png" })).toBeDefined();
    const mark = renderer.root.findByProps({ className: "cd-titlebar-wordmark-crop" });
    expect(mark.findByProps({ src: "/code-dweller-wordmark.png" })).toBeDefined();
    expect(renderer.root.findAllByProps({ "data-window-close": true })).toHaveLength(1);
    expect(renderer.root.findAllByProps({ "data-window-minimize": true })).toHaveLength(1);
    await act(async () => renderer.unmount());
  });

  test("minimize, maximize/restore and close dispatch only their corresponding Tauri actions", async () => {
    let renderer!: TestRenderer.ReactTestRenderer;
    await act(async () => { renderer = TestRenderer.create(<AppTitleBar />); });
    await act(async () => renderer.root.findByProps({ "data-window-minimize": true }).props.onClick());
    expect(current.minimize).toHaveBeenCalledOnce();
    expect(current.close).not.toHaveBeenCalled();
    expect(renderer.root.findByProps({ "data-window-maximize": true }).props["aria-label"]).toBe("Restore");
    await act(async () => renderer.root.findByProps({ "data-window-maximize": true }).props.onClick());
    expect(current.toggleMaximize).toHaveBeenCalledOnce();
    await act(async () => renderer.root.findByProps({ "data-window-close": true }).props.onClick());
    expect(current.close).toHaveBeenCalledOnce();
    await act(async () => renderer.unmount());
  });

  test("dragging only the title bar background, not a window-control button", async () => {
    let renderer!: TestRenderer.ReactTestRenderer;
    await act(async () => { renderer = TestRenderer.create(<AppTitleBar />); });
    const onMouseDown = renderer.root.findByProps({ "data-app-titlebar": true }).props.onMouseDown;
    await act(async () => onMouseDown({ button: 0, detail: 1, target: { closest: () => null } }));
    expect(current.startDragging).toHaveBeenCalledOnce();
    await act(async () => onMouseDown({ button: 0, detail: 1, target: { closest: () => ({}) } }));
    expect(current.startDragging).toHaveBeenCalledOnce();
    await act(async () => onMouseDown({ button: 0, detail: 2, target: { closest: () => null } }));
    expect(current.toggleMaximize).toHaveBeenCalledOnce();
    await act(async () => renderer.unmount());
  });
});
